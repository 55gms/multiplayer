//! Compatibility proxy for migration runs that explicitly select the original.

use axum::Router;

use crate::original::{self, Original};

pub fn router() -> Router<Option<Original>> {
    Router::new().fallback(original::proxy)
}
