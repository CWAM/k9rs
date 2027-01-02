//! A [`Client`] whose connection can be replaced while it is in use.
//!
//! Every watch, log stream and port-forward holds a clone of the session's
//! client. When the credentials in the kubeconfig change, replacing the client
//! underneath those clones keeps all of them working without reopening a view.

use std::pin::Pin;
use std::sync::{Arc, PoisonError, RwLock};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use futures::future::BoxFuture;
use http::{Request, Response};
use http_body::{Body as HttpBody, Frame, SizeHint};
use kube::Client;
use kube::client::Body;
use tokio::sync::watch;
use tokio::time::{Instant, Sleep};

/// Does the answer to `request` go on for as long as the caller likes: a watch,
/// a followed log, or a connection upgraded to a stream?
fn is_streaming<B>(request: &Request<B>) -> bool {
    request.headers().contains_key(http::header::UPGRADE)
        || request.uri().query().is_some_and(|q| {
            q.split('&')
                .any(|p| matches!(p, "watch=true" | "watch=1" | "follow=true"))
        })
}

/// A response body that fails once the request's deadline has passed, so that
/// a server that sends headers and then stalls (or trickles a huge list) is
/// given up on too.
struct Deadline {
    body: Body,
    /// `None`: no limit.
    expires: Option<(Pin<Box<Sleep>>, Duration)>,
}

impl HttpBody for Deadline {
    type Data = Bytes;
    type Error = kube::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, kube::Error>>> {
        let this = self.get_mut();
        if let Some((sleep, after)) = &mut this.expires
            && std::future::Future::poll(sleep.as_mut(), cx).is_ready()
        {
            return Poll::Ready(Some(Err(no_answer("the whole answer", *after))));
        }
        Pin::new(&mut this.body).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

fn no_answer(what: &str, after: Duration) -> kube::Error {
    kube::Error::Service(format!("{what} did not come from the API server within {after:?}").into())
}

#[derive(Clone)]
struct Forward {
    current: Arc<RwLock<Client>>,
    auth_failures: Arc<watch::Sender<u64>>,
    timeout: Option<Duration>,
    /// Logged and published at the first `401 Unauthorized`, if any.
    unauthorized_hint: Option<&'static str>,
    hinted: Arc<watch::Sender<Option<&'static str>>>,
}

impl tower::Service<Request<Body>> for Forward {
    type Response = Response<Deadline>;
    type Error = kube::Error;
    type Future = BoxFuture<'static, Result<Response<Deadline>, kube::Error>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: Request<Body>) -> Self::Future {
        let client = self
            .current
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let failures = self.auth_failures.clone();
        let timeout = self.timeout;
        let hint = self
            .unauthorized_hint
            .map(|hint| (hint, Arc::clone(&self.hinted)));
        let streaming = is_streaming(&request);
        Box::pin(async move {
            // One deadline for the headers and, unless it streams, the body.
            let until = timeout.map(|after| (Instant::now() + after, after));
            let send = client.send(request);
            let result = match until {
                Some((at, after)) => tokio::time::timeout_at(at, send)
                    .await
                    .unwrap_or_else(|_| Err(no_answer("an answer", after))),
                None => send.await,
            };
            if let Err(e) = &result
                && is_auth_error(e)
            {
                failures.send_modify(|n| *n += 1);
            }
            if let (Ok(response), Some((hint, hinted))) = (&result, hint)
                && response.status() == http::StatusCode::UNAUTHORIZED
                && hinted.send_if_modified(|h| h.replace(hint).is_none())
            {
                tracing::warn!("401 Unauthorized from the API server; {hint}");
            }
            let expires = until
                .filter(|_| !streaming)
                .map(|(at, after)| (Box::pin(tokio::time::sleep_until(at)), after));
            result.map(|r| r.map(|body| Deadline { body, expires }))
        })
    }
}

/// Did getting credentials fail (for example an exec plugin that now needs
/// input to refresh a token)?
pub(crate) fn is_auth_error(e: &kube::Error) -> bool {
    match e {
        kube::Error::Auth(_) => true,
        kube::Error::Service(inner) => {
            let mut next: Option<&(dyn std::error::Error + 'static)> = Some(inner.as_ref());
            while let Some(err) = next {
                if err.is::<kube::client::AuthError>() {
                    return true;
                }
                next = err.source();
            }
            false
        }
        _ => false,
    }
}

/// Replaces the connection behind a swappable [`Client`].
#[derive(Clone)]
pub struct ClientSwapper {
    forward: Forward,
}

impl ClientSwapper {
    /// Wrap `inner`: the returned client (and every clone of it) sends through
    /// whatever connection the swapper currently holds. `unauthorized_hint` is
    /// logged and published ([`Self::unauthorized_hint`]) once, at the first
    /// `401 Unauthorized`.
    pub fn wrap(
        inner: Client,
        timeout: Option<Duration>,
        unauthorized_hint: Option<&'static str>,
    ) -> (Client, Self) {
        let namespace = inner.default_namespace().to_owned();
        let forward = Forward {
            current: Arc::new(RwLock::new(inner)),
            auth_failures: Arc::new(watch::Sender::new(0)),
            timeout,
            unauthorized_hint,
            hinted: Arc::new(watch::Sender::new(None)),
        };
        let outer = Client::new(forward.clone(), namespace);
        (outer, Self { forward })
    }

    /// Send all further requests through `inner`.
    pub fn replace(&self, inner: Client) {
        *self
            .forward
            .current
            .write()
            .unwrap_or_else(PoisonError::into_inner) = inner;
    }

    /// Counts requests that failed because no credentials could be obtained.
    pub fn auth_failures(&self) -> watch::Receiver<u64> {
        self.forward.auth_failures.subscribe()
    }

    /// The hint given to [`Self::wrap`], once a response was `401 Unauthorized`.
    pub fn unauthorized_hint(&self) -> watch::Receiver<Option<&'static str>> {
        self.forward.hinted.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_silent_server_times_out() {
        let silent = tower::service_fn(|_: Request<Body>| {
            std::future::pending::<Result<Response<Body>, std::convert::Infallible>>()
        });
        let after = Duration::from_secs(3);
        let (client, _) = ClientSwapper::wrap(Client::new(silent, "default"), Some(after), None);
        let err = client.apiserver_version().await.unwrap_err();
        assert!(err.to_string().contains("did not come"), "{err}");
    }

    /// Headers at once, then a body that never ends.
    #[tokio::test(start_paused = true)]
    async fn a_stalled_body_times_out_unless_it_streams() {
        let stalls = tower::service_fn(|_: Request<Body>| async {
            let body = http_body_util::StreamBody::new(futures::stream::pending::<
                Result<Frame<Bytes>, std::convert::Infallible>,
            >());
            Ok::<_, std::convert::Infallible>(Response::new(body))
        });
        let after = Duration::from_secs(3);
        let (client, _) = ClientSwapper::wrap(Client::new(stalls, "default"), Some(after), None);
        let err = client.apiserver_version().await.unwrap_err();
        assert!(err.to_string().contains("did not come"), "{err}");

        let watch = Request::get("/api/v1/pods?watch=true")
            .body(Body::empty())
            .expect("request");
        let body = client.send(watch).await.expect("headers").into_body();
        let read = tokio::time::timeout(after * 10, body.collect_bytes()).await;
        assert!(read.is_err(), "a watch is not cut off");
    }

    #[tokio::test]
    async fn the_first_401_publishes_the_hint() {
        let unauthorized = || {
            tower::service_fn(|_: Request<Body>| async {
                let mut response = Response::new(Body::empty());
                *response.status_mut() = http::StatusCode::UNAUTHORIZED;
                Ok::<_, std::convert::Infallible>(response)
            })
        };
        let (client, swapper) =
            ClientSwapper::wrap(Client::new(unauthorized(), "default"), None, Some("try X"));
        let mut hint = swapper.unauthorized_hint();
        assert_eq!(*hint.borrow(), None);
        let _ = client.apiserver_version().await;
        assert!(hint.has_changed().expect("open"));
        assert_eq!(*hint.borrow_and_update(), Some("try X"));
        let _ = client.apiserver_version().await;
        assert!(!hint.has_changed().expect("open"), "once");
        let (client, swapper) =
            ClientSwapper::wrap(Client::new(unauthorized(), "default"), None, None);
        let _ = client.apiserver_version().await;
        assert_eq!(
            *swapper.unauthorized_hint().borrow(),
            None,
            "no hint, nothing"
        );
    }
}
