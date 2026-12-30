//! Tower 全局与可组合并发预算及 fail-fast 503 过载响应适配（启用 `tower` feature 后可用）。

use std::{
    future::Future,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use axum::{
    http::{Request, StatusCode},
    response::{IntoResponse, Response},
};
use tokio::sync::Semaphore;
use tower::{Layer, Service};

use crate::{config::MAX_CONCURRENCY, error::AxumError, server::AxumServerBuilder};

/// 可自由挂载在任意中间件位置（例如统一异常包装层内侧）的 fail-fast 并发限制 [`Layer`]。
///
/// 全部克隆实例共享同一份有界 [`Semaphore`] 并发许可；请求超限时立即返回脱敏 HTTP 503
/// Service Unavailable（不排队），且当请求完成或被外部取消时自动释放许可。
#[derive(Clone, Debug)]
pub struct ConcurrencyLimitLayer {
    /// 最大并发许可数（仅供诊断展示）。
    max_concurrency: usize,
    /// 全克隆共享的并发许可信号量。
    semaphore: Arc<Semaphore>,
}

impl ConcurrencyLimitLayer {
    /// 返回配置的最大并发上限。
    #[must_use]
    pub const fn max_concurrency(&self) -> usize {
        self.max_concurrency
    }
}

/// 构造经过范围校验（`1..=65,536`）的可组合 fail-fast 503 并发限制 [`ConcurrencyLimitLayer`]。
///
/// 若将其手动挂载到自定义异常包装中间件内侧，请同时调用
/// [`AxumServerBuilder::without_default_concurrency_limit`]，避免外层默认并发限制叠加造成双重限流。
///
/// # Errors
///
/// `max_concurrency` 为 `0` 或大于 `65,536` 时返回
/// `AxumError::InvalidConfig { field: "max_concurrency" }`。
pub fn concurrency_limit_layer(max_concurrency: usize) -> Result<ConcurrencyLimitLayer, AxumError> {
    if !(1..=MAX_CONCURRENCY).contains(&max_concurrency) {
        return Err(AxumError::InvalidConfig {
            field: "max_concurrency",
        });
    }
    Ok(ConcurrencyLimitLayer {
        max_concurrency,
        semaphore: Arc::new(Semaphore::new(max_concurrency)),
    })
}

impl<S> Layer<S> for ConcurrencyLimitLayer {
    type Service = ConcurrencyLimitService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        ConcurrencyLimitService {
            inner,
            semaphore: Arc::clone(&self.semaphore),
        }
    }
}

/// [`ConcurrencyLimitLayer`] 包装后的实际 Tower 服务实现。
#[derive(Clone, Debug)]
pub struct ConcurrencyLimitService<S> {
    /// 被包装的内层服务。
    inner: S,
    /// 共享并发许可信号量。
    semaphore: Arc<Semaphore>,
}

impl<S, B> Service<Request<B>> for ConcurrencyLimitService<S>
where
    S: Service<Request<B>, Response = Response>,
    S::Future: Send + 'static,
    S::Error: Send + 'static,
{
    type Response = Response;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Response, S::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: Request<B>) -> Self::Future {
        let Ok(permit) = Arc::clone(&self.semaphore).try_acquire_owned() else {
            return Box::pin(async {
                Ok((StatusCode::SERVICE_UNAVAILABLE, "service overloaded").into_response())
            });
        };
        let future = self.inner.call(request);
        Box::pin(async move {
            let _permit = permit;
            future.await
        })
    }
}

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
        self.disable_default_concurrency_limit = false;
        self.concurrency_override = Some(max);
        Ok(self)
    }

    /// 禁用 [`Self::build`] 自动挂载的最外层默认并发限制。
    ///
    /// 适用于调用方已通过 [`concurrency_limit_layer`] 将并发控制手动安放在自定义异常包络
    /// 中间件内侧的场景，防止内外层叠加两套并发限制。
    #[must_use]
    pub fn without_default_concurrency_limit(mut self) -> Self {
        self.disable_default_concurrency_limit = true;
        self
    }

    /// 在 [`Self::build`] 阶段真实挂载全局并发限制与 503 过载保护 Layer。
    pub(crate) fn finalize_tower(mut self) -> Self {
        if self.disable_default_concurrency_limit {
            return self;
        }
        let effective = self
            .concurrency_override
            .unwrap_or_else(|| self.config.max_concurrency());
        let layer = ConcurrencyLimitLayer {
            max_concurrency: effective,
            semaphore: Arc::new(Semaphore::new(effective)),
        };
        self.router = self.router.layer(layer);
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
