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
