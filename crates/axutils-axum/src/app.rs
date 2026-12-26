//! 类型安全的 Axum 应用路由与延迟中间件组装器。
//!
//! 与 3.x 将空路由 `matched_route_layer` 错误延迟至 `build()` 不同，本模块在路由收敛入口
//! （[`AxumApp::with_state`] 与 [`AxumApp::into_server_builder`]）即刻返回 `Result`，
//! 彻底消除隐式延迟报错字段。

use std::{convert::Infallible, fmt};

use axum::{
    Router,
    extract::Request,
    handler::Handler,
    response::IntoResponse,
    routing::{MethodRouter, Route},
};
use tower::{Layer, Service};

use crate::{config::AxumConfig, error::AxumError, server::AxumServerBuilder};

/// 尚未登记任何延迟 layer 时的零分配函数指针类型。
type IdentityLayerStack = fn(Router) -> Router;

/// 空 layer 栈恒等映射函数。
fn identity(router: Router) -> Router {
    router
}

/// 保留 Axum missing-state 类型 `S` 并按声明顺序组装中间件的应用构建器。
///
/// `G` 与 `R` 分别保存全局与仅匹配路由的延迟 layer 栈，调用方无需显式书写后两个泛型参数。
/// 构建期完全在内存中操作，不绑定端口、不访问网络。
///
/// # Examples
///
/// ```
/// use axum::routing;
/// use axutils_axum::AxumApp;
///
/// let builder = AxumApp::new()
///     .route("/health", routing::get(|| async { "ok" }))
///     .into_server_builder()
///     .unwrap();
/// let _server = builder.build().unwrap();
/// ```
pub struct AxumApp<S = (), G = IdentityLayerStack, R = IdentityLayerStack> {
    /// 尚未完成状态收敛的 Axum 路由器。
    router: Router<S>,
    /// 延迟应用于整个 `Router` 的全局 layer 栈（按先声明先处理请求的顺序）。
    global: G,
    /// 延迟应用于已匹配路由的 layer 栈（不包裹 404 fallback）。
    matched: R,
    /// 是否登记过 `with_matched_route_layer`，用于收敛时拦截空路由并避免 Axum panic。
    has_matched_layer: bool,
}

impl<S, G, R> fmt::Debug for AxumApp<S, G, R> {
    /// 仅展示非敏感构建标志，不要求状态或闭包实现 `Debug`。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AxumApp")
            .field("has_matched_layer", &self.has_matched_layer)
            .finish_non_exhaustive()
    }
}

impl<S> AxumApp<S>
where
    S: Clone + Send + Sync + 'static,
{
    /// 创建一个空的原生 [`axum::Router<S>`]，保留 missing-state 类型约束。
    pub fn create_router() -> Router<S> {
        Router::new()
    }

    /// 从已有的原生 [`axum::Router<S>`] 构造应用构建器。
    #[must_use]
    pub fn from_router(router: Router<S>) -> Self {
        Self {
            router,
            global: identity,
            matched: identity,
            has_matched_layer: false,
        }
    }
}

impl<S, G, R> AxumApp<S, G, R>
where
    S: Clone + Send + Sync + 'static,
{
    /// 在指定路径注册一个 [`MethodRouter<S>`]。
    #[must_use]
    pub fn route(self, path: &str, route: MethodRouter<S>) -> Self {
        Self {
            router: self.router.route(path, route),
            ..self
        }
    }

    /// 在指定路径注册一个错误类型为 `Infallible` 的 Tower service。
    #[must_use]
    pub fn route_service<T>(self, path: &str, service: T) -> Self
    where
        T: Service<Request, Error = Infallible> + Clone + Send + Sync + 'static,
        T::Response: IntoResponse,
        T::Future: Send + 'static,
    {
        Self {
            router: self.router.route_service(path, service),
            ..self
        }
    }

    /// 将具有相同 missing-state 的子路由器嵌套到指定路径前缀下。
    #[must_use]
    pub fn nest(self, path: &str, router: Router<S>) -> Self {
        Self {
            router: self.router.nest(path, router),
            ..self
        }
    }

    /// 合并另一个可转换为 [`Router<S>`] 的路由器。
    #[must_use]
    pub fn merge<T>(self, router: T) -> Self
    where
        T: Into<Router<S>>,
    {
        Self {
            router: self.router.merge(router),
            ..self
        }
    }

    /// 设置未匹配任何路由时的 fallback handler。
    #[must_use]
    pub fn fallback<H, T>(self, handler: H) -> Self
    where
        H: Handler<T, S>,
        T: 'static,
    {
        Self {
            router: self.router.fallback(handler),
            ..self
        }
    }

    /// 将自定义 Tower layer 登记到全局栈（覆盖所有路由与 fallback）。
    ///
    /// 按 `a`、`b` 顺序登记时，请求处理顺序为 `a -> b -> handler`，响应顺序反向。
    #[must_use]
    pub fn with_layer<L>(self, layer: L) -> AxumApp<S, impl FnOnce(Router) -> Router, R>
    where
        L: Layer<Route> + Clone + Send + Sync + 'static,
        L::Service: Service<Request> + Clone + Send + Sync + 'static,
        <L::Service as Service<Request>>::Response: IntoResponse + 'static,
        <L::Service as Service<Request>>::Error: Into<Infallible> + 'static,
        <L::Service as Service<Request>>::Future: Send + 'static,
        G: FnOnce(Router) -> Router,
    {
        let previous = self.global;
        // 将新 layer 置于旧栈内侧，保证先声明的 layer 位于最外层先接收请求。
        AxumApp {
            router: self.router,
            global: move |router: Router| previous(router.layer(layer)),
            matched: self.matched,
            has_matched_layer: self.has_matched_layer,
        }
    }

    /// 将自定义 Tower layer 登记到已匹配路由栈（不覆盖 404 fallback）。
    ///
    /// 若收敛时路由器中没有任何已注册路由，[`Self::with_state`] 或
    /// [`Self::into_server_builder`] 会立即返回
    /// `Err(AxumError::InvalidConfig { field: "matched_route_layer" })`，而非触发 Axum panic。
    #[must_use]
    pub fn with_matched_route_layer<L>(
        self,
        layer: L,
    ) -> AxumApp<S, G, impl FnOnce(Router) -> Router>
    where
        L: Layer<Route> + Clone + Send + Sync + 'static,
        L::Service: Service<Request> + Clone + Send + Sync + 'static,
        <L::Service as Service<Request>>::Response: IntoResponse + 'static,
        <L::Service as Service<Request>>::Error: Into<Infallible> + 'static,
        <L::Service as Service<Request>>::Future: Send + 'static,
        R: FnOnce(Router) -> Router,
    {
        let previous = self.matched;
        AxumApp {
            router: self.router,
            global: self.global,
            matched: move |router: Router| previous(router.route_layer(layer)),
            has_matched_layer: true,
        }
    }
}

impl<S, G, R> AxumApp<S, G, R>
where
    S: Clone + Send + Sync + 'static,
    G: FnOnce(Router) -> Router,
    R: FnOnce(Router) -> Router,
{
    /// 注入应用状态 `state` 并立即收敛为 [`AxumServerBuilder`]。
    ///
    /// # Errors
    ///
    /// 当存在 `with_matched_route_layer` 但路由器未注册任何路由时，立即返回
    /// `AxumError::InvalidConfig { field: "matched_route_layer" }`。
    pub fn with_state(self, state: S) -> Result<AxumServerBuilder, AxumError> {
        let Self {
            router,
            global,
            matched,
            has_matched_layer,
        } = self;
        finish_router(router.with_state(state), global, matched, has_matched_layer)
    }
}

/// 按 matched 内层、global 外层的顺序收敛 `Router`；空路由存在 matched layer 时立即报错。
fn finish_router<G, R>(
    router: Router,
    global: G,
    matched: R,
    has_matched_layer: bool,
) -> Result<AxumServerBuilder, AxumError>
where
    G: FnOnce(Router) -> Router,
    R: FnOnce(Router) -> Router,
{
    if has_matched_layer && !router.has_routes() {
        return Err(AxumError::InvalidConfig {
            field: "matched_route_layer",
        });
    }
    let router = global(matched(router));
    Ok(AxumServerBuilder::new(router, AxumConfig::default()))
}

impl AxumApp<()> {
    /// 创建一个空的无状态应用构建器。
    #[must_use]
    pub fn new() -> Self {
        Self::from_router(Self::create_router())
    }
}

impl<G, R> AxumApp<(), G, R>
where
    G: FnOnce(Router) -> Router,
    R: FnOnce(Router) -> Router,
{
    /// 将无 missing-state 的应用立即收敛为 [`AxumServerBuilder`]。
    ///
    /// # Errors
    ///
    /// 当存在 `with_matched_route_layer` 但路由器未注册任何路由时，立即返回
    /// `AxumError::InvalidConfig { field: "matched_route_layer" }`。
    pub fn into_server_builder(self) -> Result<AxumServerBuilder, AxumError> {
        let Self {
            router,
            global,
            matched,
            has_matched_layer,
        } = self;
        finish_router(router, global, matched, has_matched_layer)
    }
}

impl Default for AxumApp<()> {
    /// 等价于 [`AxumApp::new`]。
    fn default() -> Self {
        Self::new()
    }
}
