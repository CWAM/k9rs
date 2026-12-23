//! A [`Client`] whose connection can be replaced while it is in use.
//!
//! Every watch, log stream and port-forward holds a clone of the session's
//! client. When the credentials in the kubeconfig change, replacing the client
//! underneath those clones keeps all of them working without reopening a view.

use std::sync::{Arc, PoisonError, RwLock};
use std::task::{Context, Poll};
use std::time::Duration;

use futures::future::BoxFuture;
use http::{Request, Response};
use kube::Client;
use kube::client::Body;
use tokio::sync::watch;

#[derive(Clone)]
struct Forward {
    current: Arc<RwLock<Client>>,
    auth_failures: Arc<watch::Sender<u64>>,
    timeout: Option<Duration>,
}

impl tower::Service<Request<Body>> for Forward {
    type Response = Response<Body>;
    type Error = kube::Error;
    type Future = BoxFuture<'static, Result<Response<Body>, kube::Error>>;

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
        Box::pin(async move {
            let send = client.send(request);
            let result = match timeout {
                Some(after) => tokio::time::timeout(after, send).await.unwrap_or_else(|_| {
                    Err(kube::Error::Service(
                        format!("no answer from the API server within {after:?}").into(),
                    ))
                }),
                None => send.await,
            };
            if let Err(e) = &result
                && is_auth_error(e)
            {
                failures.send_modify(|n| *n += 1);
            }
            result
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
    /// whatever connection the swapper currently holds.
    pub fn wrap(inner: Client, timeout: Option<Duration>) -> (Client, Self) {
        let namespace = inner.default_namespace().to_owned();
        let forward = Forward {
            current: Arc::new(RwLock::new(inner)),
            auth_failures: Arc::new(watch::Sender::new(0)),
            timeout,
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
        let (client, _) = ClientSwapper::wrap(Client::new(silent, "default"), Some(after));
        let err = client.apiserver_version().await.unwrap_err();
        assert!(err.to_string().contains("no answer"), "{err}");
    }
}
