//! Tower 全局并发预算与 fail-fast 503 过载响应适配（启用 `tower` feature 后可用）。

use axum::{BoxError, error_handling::HandleErrorLayer, http::StatusCode};
use tower::{
    ServiceBuilder,
    limit::GlobalConcurrencyLimitLayer,
    load_shed::{LoadShedLayer, error::Overloaded},
};

use crate::{config::MAX_CONCURRENCY, error::AxumError, server::AxumServerBuilder};

impl AxumServerBuilder {
    /// 显式设置全局 fail-fast 并发上限（范围 `1..=65,536`，优先于 `AxumConfig::max_concurrency`）。
    ///
    /// 全路由与 fallback 共享同一份并发许可，超限时立即返回脱敏 HTTP 503 Service Unavailable，
    /// 不会排队堆积。实际 Layer 在 [`Self::build`] 时统一挂载，避免重复叠层。
    ///
    /// # Errors
    ///
    /// `max` 为 `0` 或大于 `65,536` 时返回 `AxumError::InvalidConfig { field: "max_concurrency" }`。
    pub fn with_concurrency_limit(mut self, max: usize) -> Result<Self, AxumError> {
        if !(1..=MAX_CONCURRENCY).contains(&max) {
            return Err(AxumError::InvalidConfig {
                field: "max_concurrency",
            });
        }
        self.concurrency_override = Some(max);
        Ok(self)
    }

    /// 在 [`Self::build`] 阶段真实挂载全局并发限制与 503 过载保护 Layer。
    pub(crate) fn finalize_tower(mut self) -> Self {
        let effective = self
            .concurrency_override
            .unwrap_or_else(|| self.config.max_concurrency());
        let stack = ServiceBuilder::new()
            .layer(HandleErrorLayer::new(|error: BoxError| async move {
                if error.is::<Overloaded>() {
                    (StatusCode::SERVICE_UNAVAILABLE, "service overloaded")
                } else {
                    (StatusCode::INTERNAL_SERVER_ERROR, "service error")
                }
            }))
            .layer(LoadShedLayer::new())
            .layer(GlobalConcurrencyLimitLayer::new(effective));
        self.router = self.router.layer(stack);
        self
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::{
        Router,
        body::Body,
        http::{Request, StatusCode},
        routing::get,
    };
    use tokio::sync::Notify;
    use tower::ServiceExt;

    use crate::{AxumApp, AxumConfig};

    #[tokio::test]
    async fn config_max_concurrency_is_really_mounted_and_covers_all_routes() {
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let router = Router::new()
            .route(
                "/held",
                get({
                    let entered = Arc::clone(&entered);
                    let release = Arc::clone(&release);
                    move || async move {
                        entered.notify_one();
                        release.notified().await;
                        "ok"
                    }
                })
                .post(|| async { "post" }),
            )
            .route("/other", get(|| async { "other" }))
            .fallback(|| async { "fallback" });

        let config = AxumConfig::new().with_max_concurrency(1).unwrap();
        let builder = AxumApp::from_router(router)
            .into_server_builder()
            .unwrap()
            .config(config)
            .finalize_tower();

        let first_router = builder.router.clone();
        let first = tokio::spawn(async move {
            first_router
                .oneshot(Request::builder().uri("/held").body(Body::empty()).unwrap())
                .await
                .unwrap()
        });
        entered.notified().await;

        for (method, path) in [("GET", "/other"), ("POST", "/held"), ("GET", "/missing")] {
            let response = builder
                .router
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(path)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        }

        release.notify_one();
        assert_eq!(first.await.unwrap().status(), StatusCode::OK);
    }
}
