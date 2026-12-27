//! The fixed list of error codes. Apps decide by `code`; `message` can be shown as it is.

use serde::{Deserialize, Serialize};

macro_rules! codes {
    ($($variant:ident, $wire:literal, $retry:literal, $http:literal, $msg:literal;)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum ErrorCode { $(#[serde(rename = $wire)] $variant),* }

        impl ErrorCode {
            pub const ALL: &'static [ErrorCode] = &[$(ErrorCode::$variant),*];
            pub fn wire(self) -> &'static str { match self { $(Self::$variant => $wire),* } }
            pub fn default_message(self) -> &'static str { match self { $(Self::$variant => $msg),* } }
            pub fn retryable(self) -> bool { match self { $(Self::$variant => $retry),* } }
            pub fn http_status(self) -> u16 { match self { $(Self::$variant => $http),* } }
        }
    };
}

codes! {
    PermissionRequired, "permission_required", true, 403, "需要先向车主申请这项权限";
    PermissionDenied, "permission_denied", false, 403, "车主没有允许这项权限";
    NotDeclared, "not_declared", false, 403, "应用没有在 evpkg.json 里声明这项权限";
    NotSupported, "not_supported", false, 404, "这台车或当前位置不支持这项功能";
    NotParked, "not_parked", true, 409, "请先挂入 P 挡并停稳";
    VehicleOffline, "vehicle_offline", true, 503, "没有连接到车辆";
    VehicleRejected, "vehicle_rejected", true, 409, "车辆拒绝执行";
    Timeout, "timeout", true, 504, "没有等到回应，结果未知";
    QuotaExceeded, "quota_exceeded", false, 507, "超出了应用可用的空间，或者车机的空间不够了";
    RateLimited, "rate_limited", true, 429, "请求太频繁，请稍后再试";
    InvalidParams, "invalid_params", false, 400, "参数有误";
    NetworkBlocked, "network_blocked", false, 403, "这个网址不允许访问";
    NetworkFailed, "network_failed", true, 502, "网络请求失败";
    DeviceNotLinked, "device_not_linked", false, 409, "还没有连接这台设备，请先让车主选择";
    DeviceAway, "device_away", true, 503, "现在不在这台设备所在的网络里";
    CancelledByOwner, "cancelled_by_owner", true, 409, "已取消";
    NoDisplay, "no_display", true, 409, "车机上没有打开的页面，无法请车主确认";
    Disconnected, "disconnected", true, 503, "和 EvuiOS 的连接断过，不知道这件事做成了没有";
    SessionExpired, "session_expired", true, 401, "页面已过期，请重新打开";
    AppFailed, "app_failed", true, 502, "另一个应用没能完成";
    InstallFailed, "install_failed", false, 422, "应用没有装上";
    Internal, "internal", true, 500, "平台内部错误";
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiError {
    pub code: ErrorCode,
    pub message: String,
    pub retryable: bool,
}

impl ApiError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), retryable: code.retryable() }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidParams, message)
    }
}

impl From<ErrorCode> for ApiError {
    fn from(code: ErrorCode) -> Self {
        Self::new(code, code.default_message())
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code.wire(), self.message)
    }
}

impl std::error::Error for ApiError {}
