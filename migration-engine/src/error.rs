use std::path::PathBuf;
use thiserror::Error;

#[derive(Error, Debug)]
pub enum Error {
    #[error("IO error on '{path}': {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("walkdir error: {0}")]
    WalkDir(#[from] walkdir::Error),

    #[error("{0}")]
    Generic(String),
}

pub type Result<T> = std::result::Result<T, Error>;

pub fn io_err(path: impl Into<PathBuf>, source: std::io::Error) -> Error {
    Error::Io {
        path: path.into(),
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_io_err_message() {
        let err = io_err(
            PathBuf::from("/tmp/test.txt"),
            std::io::Error::new(std::io::ErrorKind::NotFound, "not found"),
        );
        let msg = format!("{err}");
        assert!(msg.contains("/tmp/test.txt"));
        assert!(msg.contains("not found"));
    }

    #[test]
    fn test_generic_error_message() {
        let err = Error::Generic("something broke".into());
        assert_eq!(format!("{err}"), "something broke");
    }

    #[test]
    fn test_walkdir_error() {
        let inner = walkdir::WalkDir::new("/nonexistent/path/foobar123")
            .into_iter()
            .next()
            .unwrap()
            .unwrap_err();
        let err = Error::WalkDir(inner);
        let msg = format!("{err}");
        assert!(msg.contains("walkdir"), "{msg}");
    }

    #[test]
    fn test_error_is_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Error>();
    }
}
