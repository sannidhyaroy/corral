//! Replies that survive the app going away (`keep_replies = yes`; off by default).
//!
//! Phones cut an app's connection when it moves to the background; llama-server then stops generating and the reply
//! is lost. With this on, the gate reads each chat reply from the router itself and passes it on, so:
//! - a reply keeps generating when the app goes away, and is kept for a while;
//! - the same request sent again by the same device (a retry, a regenerate) gets that reply instead of a new one: the
//!   finished text at once, or, while it's still being written, everything so far and then the rest live. Such answers
//!   carry `X-Corral-Replay: interrupted-reply`;
//! - any other request from that device cancels its abandoned, unfinished replies first, so a new message never waits
//!   behind one.
//!
//! A reply the app received to its last byte is forgotten at once, so a regenerate after a complete answer asks for a
//! new one. The cost: an app's stop button looks the same as going away, so a stopped reply is still written to the end
//! unless another request follows.

use std::collections::HashMap;
use std::convert::Infallible;
use std::fmt::Display;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use http_body_util::BodyExt;
use hyper::body::{Bytes, Frame};
use hyper::header::{HeaderMap, HeaderValue};
use hyper::{Response, StatusCode};
use tokio::sync::mpsc;
use tokio::task::AbortHandle;

use super::Body;

/// How long a reply nobody collected is kept.
const KEEP_FOR: Duration = Duration::from_mins(30);
/// Above this many bytes of kept replies, the oldest finished ones go first.
const MAX_BYTES: usize = 64 * 1024 * 1024;
pub const REPLAY_HEADER: &str = "x-corral-replay";

/// Which reply a request asks for: the same device sending the same request to the same path.
pub type Key = [u8; 32];

pub fn key(device: &str, path: &str, body: &[u8]) -> Key {
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    for part in [device.as_bytes(), b"\0", path.as_bytes(), b"\0", body] {
        digest.update(part);
    }
    digest.finish().as_ref().try_into().expect("SHA-256 is 32 bytes")
}

struct Reply {
    /// Which relay writes it: a reply forgotten while its relay reads the last bytes must not mix into a new one.
    id: u64,
    device: String,
    status: StatusCode,
    headers: HeaderMap,
    frames: Vec<Bytes>,
    size: usize,
    done: bool,
    /// When the router finished it.
    finished: Option<Instant>,
    /// Where new frames go: one sender per app currently receiving it.
    listeners: Vec<mpsc::UnboundedSender<Bytes>>,
    /// Apps currently receiving it (their response bodies still exist).
    attached: usize,
    relay: Option<AbortHandle>,
}

static REPLIES: LazyLock<Mutex<HashMap<Key, Reply>>> = LazyLock::new(Mutex::default);
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn with<R>(change: impl FnOnce(&mut HashMap<Key, Reply>) -> R) -> R {
    change(&mut REPLIES.lock().unwrap_or_else(PoisonError::into_inner))
}

/// An app's view of a reply. When it has passed on the end of the reply, the reply is forgotten; when it goes away
/// earlier, the reply stays for a retry.
struct Listener {
    key: Key,
    id: u64,
    frames: mpsc::UnboundedReceiver<Bytes>,
    complete: bool,
}

/// The last event of a streamed reply. Apps often close the connection as soon as they see it, before the stream
/// itself ends, so passing it on counts as delivering the reply in full.
const STREAM_END: &[u8] = b"data: [DONE]";

impl hyper::body::Body for Listener {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        match self.frames.poll_recv(cx) {
            Poll::Ready(Some(data)) => {
                if data.windows(STREAM_END.len()).any(|window| window == STREAM_END) {
                    self.complete = true;
                }
                Poll::Ready(Some(Ok(Frame::data(data))))
            }
            Poll::Ready(None) => {
                self.complete = true;
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let complete = self.complete;
        with(|replies| {
            let Some(reply) = replies.get_mut(&self.key).filter(|reply| reply.id == self.id) else {
                return;
            };
            reply.attached = reply.attached.saturating_sub(1);
            if complete {
                replies.remove(&self.key);
            } else if reply.attached == 0 && reply.done {
                println!("replies: kept an interrupted reply ({} bytes) for a retry", reply.size);
            }
        });
    }
}

fn respond(
    key: Key,
    id: u64,
    status: StatusCode,
    headers: &HeaderMap,
    frames: mpsc::UnboundedReceiver<Bytes>,
) -> Response<Body> {
    let body = Listener {
        key,
        id,
        frames,
        complete: false,
    };
    let mut response = Response::new(body.map_err(|never| match never {}).boxed());
    *response.status_mut() = status;
    *response.headers_mut() = headers.clone();
    response
}

/// Sends a router reply on to the app through the gate, so it keeps generating if the app goes away. `busy` lives
/// until the router has finished; `active` is called for each piece of the reply.
pub fn relay<B>(
    key: Key,
    device: String,
    response: Response<B>,
    busy: impl Send + 'static,
    active: fn(),
) -> Response<Body>
where
    B: hyper::body::Body<Data = Bytes> + Send + Unpin + 'static,
    B::Error: Display,
{
    let (parts, mut body) = response.into_parts();
    let (sender, receiver) = mpsc::unbounded_channel();
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    tidy();
    with(|replies| {
        replies.insert(
            key,
            Reply {
                id,
                device,
                status: parts.status,
                headers: parts.headers.clone(),
                frames: Vec::new(),
                size: 0,
                done: false,
                finished: None,
                listeners: vec![sender],
                attached: 1,
                relay: None,
            },
        );
    });
    let task = tokio::spawn(async move {
        let _busy = busy;
        while let Some(frame) = body.frame().await {
            match frame {
                Ok(frame) => {
                    if let Ok(data) = frame.into_data() {
                        active();
                        add(key, id, data);
                    }
                }
                Err(error) => {
                    eprintln!("replies: the router's reply broke off: {error}");
                    break;
                }
            }
        }
        finish(key, id);
    });
    with(|replies| {
        if let Some(reply) = replies.get_mut(&key).filter(|reply| reply.id == id) {
            reply.relay = Some(task.abort_handle());
        }
    });
    respond(key, id, parts.status, &parts.headers, receiver)
}

fn add(key: Key, id: u64, data: Bytes) {
    with(|replies| {
        if let Some(reply) = replies.get_mut(&key).filter(|reply| reply.id == id) {
            reply.size += data.len();
            reply.listeners.retain(|listener| listener.send(data.clone()).is_ok());
            reply.frames.push(data);
        }
    });
}

fn finish(key: Key, id: u64) {
    with(|replies| {
        if let Some(reply) = replies.get_mut(&key).filter(|reply| reply.id == id) {
            reply.done = true;
            reply.finished = Some(Instant::now());
            reply.relay = None;
            // Dropping the senders ends every app's stream once it has received what's queued
            reply.listeners.clear();
            if reply.attached == 0 {
                println!("replies: kept an interrupted reply ({} bytes) for a retry", reply.size);
            }
        }
    });
}

/// The kept reply for this request, if its first delivery was cut off: everything written so far, then the rest as
/// it comes. `None` means the request should go to the router as usual.
pub fn replay(key: Key) -> Option<Response<Body>> {
    let (id, status, mut headers, receiver) = with(|replies| {
        let reply = replies.get_mut(&key)?;
        let (sender, receiver) = mpsc::unbounded_channel();
        for frame in &reply.frames {
            let _ = sender.send(frame.clone());
        }
        if !reply.done {
            reply.listeners.push(sender);
        }
        reply.attached += 1;
        Some((reply.id, reply.status, reply.headers.clone(), receiver))
    })?;
    println!("replies: replayed an interrupted reply");
    headers.insert(REPLAY_HEADER, HeaderValue::from_static("interrupted-reply"));
    Some(respond(key, id, status, &headers, receiver))
}

/// Stops this device's unfinished replies that no app is receiving any more, except the one being asked for: the
/// device has moved on, and with one model slot a new message would otherwise wait behind them.
pub fn cancel_abandoned(device: &str, except: Key) {
    with(|replies| {
        replies.retain(|key, reply| {
            let abandoned = reply.device == device && *key != except && !reply.done && reply.attached == 0;
            if abandoned {
                if let Some(relay) = &reply.relay {
                    relay.abort();
                }
                println!("replies: cancelled an abandoned reply ({} bytes so far)", reply.size);
            }
            !abandoned
        });
    });
}

/// Forgets finished replies nobody collected within `KEEP_FOR`, then the oldest finished ones while the total is above
/// `MAX_BYTES`.
fn tidy() {
    with(|replies| {
        replies.retain(|_, reply| {
            reply.attached > 0 || reply.finished.is_none_or(|finished| finished.elapsed() < KEEP_FOR)
        });
        let mut total: usize = replies.values().map(|reply| reply.size).sum();
        while total > MAX_BYTES {
            let oldest = replies
                .iter()
                .filter(|(_, reply)| reply.done && reply.attached == 0)
                .min_by_key(|(_, reply)| reply.finished)
                .map(|(key, _)| *key);
            let Some(oldest) = oldest else {
                break;
            };
            total -= replies.remove(&oldest).map_or(0, |reply| reply.size);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::Full;

    /// A router reply that never finishes, like a long generation.
    struct Endless;

    impl hyper::body::Body for Endless {
        type Data = Bytes;
        type Error = Infallible;

        fn poll_frame(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
            Poll::Pending
        }
    }

    /// A streamed reply that has sent its last event but not yet ended, the moment many apps hang up.
    struct UntilDone(Vec<&'static str>);

    impl hyper::body::Body for UntilDone {
        type Data = Bytes;
        type Error = Infallible;

        fn poll_frame(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
            if self.0.is_empty() {
                Poll::Pending
            } else {
                Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(self.0.remove(0).as_bytes())))))
            }
        }
    }

    fn reply(text: &'static str) -> Response<Full<Bytes>> {
        Response::new(Full::new(Bytes::from_static(text.as_bytes())))
    }

    async fn text(response: Response<Body>) -> String {
        let bytes = response.into_body().collect().await.expect("no errors").to_bytes();
        String::from_utf8(bytes.to_vec()).expect("text")
    }

    /// Lets the relay task run until it has read the router's reply.
    async fn settle() {
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
    }

    #[test]
    fn keys_tell_devices_paths_and_requests_apart() {
        let base = key("phone", "/v1/chat/completions", b"{\"a\":1}");
        assert_eq!(base, key("phone", "/v1/chat/completions", b"{\"a\":1}"));
        assert_ne!(base, key("laptop", "/v1/chat/completions", b"{\"a\":1}"));
        assert_ne!(base, key("phone", "/chat/completions", b"{\"a\":1}"));
        assert_ne!(base, key("phone", "/v1/chat/completions", b"{\"a\":2}"));
    }

    #[tokio::test]
    async fn an_app_that_hangs_up_after_the_last_event_got_it_all() {
        let id = key("hangs-up", "/v1/chat/completions", b"q");
        let events = UntilDone(vec!["data: {\"text\":\"answer\"}\n\n", "data: [DONE]\n\n"]);
        let mut body = relay(id, "hangs-up".into(), Response::new(events), (), || {}).into_body();
        // Read up to the last event, then hang up before the stream ends
        while let Some(frame) = body.frame().await {
            let data = frame.expect("no errors").into_data().expect("data");
            if data.starts_with(b"data: [DONE]") {
                break;
            }
        }
        drop(body);
        assert!(
            replay(id).is_none(),
            "a regenerate after the whole answer must reach the model"
        );
    }

    #[tokio::test]
    async fn a_reply_received_in_full_is_forgotten() {
        let id = key("delivered", "/v1/chat/completions", b"q");
        let response = relay(id, "delivered".into(), reply("whole answer"), (), || {});
        assert_eq!(text(response).await, "whole answer");
        assert!(
            replay(id).is_none(),
            "a regenerate after a complete answer must reach the model"
        );
    }

    #[tokio::test]
    async fn an_interrupted_reply_is_replayed_and_marked() {
        let id = key("interrupted", "/v1/chat/completions", b"q");
        drop(relay(id, "interrupted".into(), reply("kept answer"), (), || {}));
        settle().await;
        let again = replay(id).expect("the reply was kept");
        assert_eq!(again.headers()[REPLAY_HEADER], "interrupted-reply");
        assert_eq!(text(again).await, "kept answer");
        assert!(replay(id).is_none(), "once collected in full it's gone");
    }

    #[tokio::test]
    async fn another_request_cancels_an_abandoned_reply() {
        let id = key("moved-on", "/v1/chat/completions", b"first");
        drop(relay(id, "moved-on".into(), Response::new(Endless), (), || {}));
        cancel_abandoned("moved-on", key("moved-on", "/v1/chat/completions", b"second"));
        assert!(replay(id).is_none(), "the abandoned reply was stopped");
    }

    #[tokio::test]
    async fn the_same_request_keeps_its_unfinished_reply() {
        let id = key("retrying", "/v1/chat/completions", b"same");
        drop(relay(id, "retrying".into(), Response::new(Endless), (), || {}));
        cancel_abandoned("retrying", id);
        assert!(replay(id).is_some(), "a retry joins the reply still being written");
    }
}
