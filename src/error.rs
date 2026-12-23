use std::fmt;
use std::io;

/// 이 프로그램의 실패. 화면에는 `to_string()` 을 그대로 보여 준다.
#[derive(Debug)]
pub enum Error {
    /// 할 수 없는 요청. 사용자에게 보일 글이다.
    Message(String),
    /// 전환을 그만둔 경우. Claude 의 파일은 바꾸지 않았거나, 되돌리면 안 되는 상태다.
    Abort(String),
    /// 전환이 실패했고 파일을 되돌리지도 못한 경우. Claude 를 다시 켜면 안 된다.
    Broken(String),
    Io(io::Error),
    Json(String),
    /// 잠긴 값을 풀지 못한 경우.
    Crypto(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn message(text: impl Into<String>) -> Self {
        Self::Message(text.into())
    }

    pub fn json(text: impl Into<String>) -> Self {
        Self::Json(text.into())
    }

    pub fn is_abort(&self) -> bool {
        matches!(self, Self::Abort(_))
    }

    pub fn is_broken(&self) -> bool {
        matches!(self, Self::Broken(_))
    }

    pub fn is_io(&self) -> bool {
        matches!(self, Self::Io(_))
    }

    pub fn is_json(&self) -> bool {
        matches!(self, Self::Json(_))
    }

    /// 파일을 읽거나 쓰다가, 또는 그 내용을 해석하다가 난 실패인지. 다른 프로그램이 쓰는 도중이면 이렇게 된다.
    pub fn is_file_trouble(&self) -> bool {
        matches!(self, Self::Io(_) | Self::Json(_))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Message(text) | Self::Abort(text) | Self::Broken(text) | Self::Json(text) | Self::Crypto(text) => {
                f.write_str(text)
            }
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error.to_string())
    }
}
