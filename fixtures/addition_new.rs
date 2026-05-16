use std::collections::HashMap;
use std::sync::Arc;

pub struct RequestRouter {
    routes: HashMap<String, Arc<dyn Handler>>,
    fallback: Option<Arc<dyn Handler>>,
}

impl RequestRouter {
    pub fn new() -> Self {
        Self {
            routes: HashMap::new(),
            fallback: None,
        }
    }

    pub fn register(&mut self, path: &str, handler: Arc<dyn Handler>) {
        self.routes.insert(path.to_string(), handler);
    }
}

pub fn build_default_router() -> RequestRouter {
    let mut router = RequestRouter::new();
    router.register("/health", Arc::new(HealthHandler::default()));
    router.register("/metrics", Arc::new(MetricsHandler::default()));
    router.register("/version", Arc::new(VersionHandler::default()));
    router
}
