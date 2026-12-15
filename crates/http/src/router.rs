//! Exact method-and-path dispatch in front of a fallback handler.

use std::sync::Arc;

use crate::connection::{Handler, Request};
use crate::response::Response;

/// Dispatches on exact method and path; anything else goes to the fallback.
#[derive(Clone)]
pub struct Router {
    routes: Vec<(String, String, Arc<Handler>)>,
    fallback: Arc<Handler>,
}

impl Router {
    /// Router that sends every unmatched request to `fallback`.
    pub fn new(fallback: impl Fn(&mut Request<'_>) -> Response + Send + Sync + 'static) -> Router {
        Router {
            routes: Vec::new(),
            fallback: Arc::new(fallback),
        }
    }

    /// Adds a route for `method` and the decoded `path`; the first match wins.
    pub fn route(
        mut self,
        method: &str,
        path: &str,
        handler: impl Fn(&mut Request<'_>) -> Response + Send + Sync + 'static,
    ) -> Router {
        self.routes
            .push((method.to_string(), path.to_string(), Arc::new(handler)));
        self
    }

    /// Runs the matching handler.
    pub fn handle(&self, request: &mut Request<'_>) -> Response {
        for (method, path, handler) in &self.routes {
            if *method == request.method && *path == request.path {
                return handler(request);
            }
        }
        (self.fallback)(request)
    }

    /// The router as a handler for [`crate::Server::run`].
    pub fn into_handler(self) -> impl Fn(&mut Request<'_>) -> Response + Send + Sync + 'static {
        move |request: &mut Request<'_>| self.handle(request)
    }
}
