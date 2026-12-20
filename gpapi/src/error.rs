use std::error::Error as StdError;
use std::fmt;
use std::io::{Error as IOError, ErrorKind as IOErrorKind};

#[derive(Debug)]
pub enum ErrorKind {
    FileExists,
    DirectoryExists,
    DirectoryMissing,
    InvalidApp,
    Authentication,
    TermsOfService,
    PermissionDenied,
    InvalidResponse,
    LoginRequired,
    HttpStatus { status: u16, message: String },
    InvalidDevice(String),
    InvalidPath(String),
    ChecksumMismatch { expected: String, actual: String },
    ServerMessage(String),
    IO(IOError),
    Str(String),
    Other(Box<dyn StdError + Send + Sync>),
}

#[derive(Debug)]
pub struct Error {
    kind: ErrorKind,
}

impl Error {
    pub fn new(k: ErrorKind) -> Error {
        Error { kind: k }
    }

    pub fn kind(&self) -> &ErrorKind {
        &self.kind
    }
}

impl From<IOError> for Error {
    fn from(err: IOError) -> Error {
        if err.kind() == IOErrorKind::PermissionDenied {
            Error::new(ErrorKind::PermissionDenied)
        } else {
            Error::new(ErrorKind::IO(err))
        }
    }
}

impl From<Box<dyn StdError + Send + Sync>> for Error {
    fn from(err: Box<dyn StdError + Send + Sync>) -> Error {
        Error::new(ErrorKind::Other(err))
    }
}

impl From<reqwest::Error> for Error {
    fn from(err: reqwest::Error) -> Error {
        Error::new(ErrorKind::Other(Box::new(err)))
    }
}

impl From<prost::DecodeError> for Error {
    fn from(err: prost::DecodeError) -> Error {
        Error::new(ErrorKind::Other(Box::new(err)))
    }
}

impl From<reqwest::header::InvalidHeaderValue> for Error {
    fn from(err: reqwest::header::InvalidHeaderValue) -> Error {
        Error::new(ErrorKind::Other(Box::new(err)))
    }
}

impl From<reqwest::header::InvalidHeaderName> for Error {
    fn from(err: reqwest::header::InvalidHeaderName) -> Error {
        Error::new(ErrorKind::Other(Box::new(err)))
    }
}

impl From<url::ParseError> for Error {
    fn from(err: url::ParseError) -> Error {
        Error::new(ErrorKind::Other(Box::new(err)))
    }
}

impl From<&str> for Error {
    fn from(err: &str) -> Error {
        Error::new(ErrorKind::Str(err.to_string()))
    }
}

impl From<String> for Error {
    fn from(err: String) -> Error {
        Error::new(ErrorKind::Str(err))
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self.kind() {
            ErrorKind::IO(err) => Some(err),
            ErrorKind::Other(err) => Some(err.as_ref()),
            _ => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self.kind() {
            ErrorKind::FileExists => write!(f, "File already exists"),
            ErrorKind::InvalidApp => write!(f, "Invalid app response"),
            ErrorKind::DirectoryExists => write!(f, "Directory already exists"),
            ErrorKind::DirectoryMissing => {
                write!(f, "Destination path provided is not a valid directory")
            }
            ErrorKind::Authentication => write!(
                f,
                "Could not authenticate with Google. Please provide a valid token."
            ),
            ErrorKind::TermsOfService => write!(
                f,
                "Must accept Google Play Terms of Service before proceeding."
            ),
            ErrorKind::PermissionDenied => write!(f, "Cannot create file: permission denied"),
            ErrorKind::InvalidResponse => write!(f, "Invalid response from the remote host"),
            ErrorKind::LoginRequired => write!(f, "Logging in is required for this action"),
            ErrorKind::HttpStatus { status, message } => {
                if message.is_empty() {
                    write!(f, "HTTP error {status}")
                } else {
                    write!(f, "HTTP error {status}: {message}")
                }
            }
            ErrorKind::InvalidDevice(msg) => write!(f, "Invalid device configuration: {msg}"),
            ErrorKind::InvalidPath(msg) => write!(f, "Invalid destination path component: {msg}"),
            ErrorKind::ChecksumMismatch { expected, actual } => {
                write!(f, "Checksum mismatch: expected {expected}, got {actual}")
            }
            ErrorKind::ServerMessage(msg) => write!(f, "Google Play server error: {msg}"),
            ErrorKind::IO(err) => err.fmt(f),
            ErrorKind::Str(err) => err.fmt(f),
            ErrorKind::Other(err) => err.fmt(f),
        }
    }
}
