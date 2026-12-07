use thiserror::Error;

/// 网络工具模块专用错误类型
#[derive(Debug, Error)]
pub enum NetError {
    #[error("参数校验失败: {0}")]
    Validation(String),

    #[error("域名解析失败: {0}")]
    Resolve(String),

    #[error("IO 错误: {0}")]
    Io(#[from] std::io::Error),

    #[error("权限不足: {0}")]
    Permission(String),

    #[error("{0}")]
    Other(String),
}

impl From<opsctl_core::OpsctlError> for NetError {
    fn from(e: opsctl_core::OpsctlError) -> Self {
        NetError::Other(e.to_string())
    }
}
