use thiserror::Error;

pub type Result<T> = std::result::Result<T, AppError>;

/// Application-wide error type preserving Win32/NTSTATUS/HRESULT codes for diagnostics and UI display.
#[derive(Debug, Error)]
pub enum AppError {
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },

    #[error("{context}: {source}")]
    Json {
        context: String,
        #[source]
        source: serde_json::Error,
    },

    #[error("入力検証エラー: {0}")]
    Validation(String),

    #[error("Win32エラー ({operation}, code={code:#010x}): {message}")]
    Win32 {
        operation: String,
        code: u32,
        message: String,
    },

    #[error("NTSTATUSエラー ({operation}, status={status:#010x}): {message}")]
    NtStatus {
        operation: String,
        status: i32,
        message: String,
    },

    #[error("特権有効化エラー ({privilege}, code={code:#010x}): {message}")]
    Privilege {
        privilege: String,
        code: u32,
        message: String,
    },

    #[error("タスクスケジューラエラー ({operation}, hresult={hresult:#010x}): {message}")]
    TaskScheduler {
        operation: String,
        hresult: i32,
        message: String,
    },

    #[error("状態管理エラー: {0}")]
    State(String),
}

impl AppError {
    /// Constructs an I/O error with operation context.
    pub fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }

    /// Constructs a JSON serialization/deserialization error with context.
    pub fn json(context: impl Into<String>, source: serde_json::Error) -> Self {
        Self::Json {
            context: context.into(),
            source,
        }
    }

    /// Returns a human-readable message including error codes when available.
    pub fn user_message(&self) -> String {
        self.to_string()
    }
}
