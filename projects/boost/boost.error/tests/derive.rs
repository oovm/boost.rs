use std::path::PathBuf;

use boost_error::Error;

#[derive(Debug, Error)]
enum DemoError {
    #[error("failed at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("bad value {0} (limit {1})")]
    Value(u32, u32),
    #[error("wrapped: {0}")]
    Wrapped(#[from] ValueError),
    #[error(transparent)]
    Transparent(#[from] std::io::Error),
}

#[derive(Debug, PartialEq, Eq, Error)]
enum ValueError {
    #[error("too large: {0}")]
    TooLarge(u32),
}

#[test]
fn named_fields_and_path_display() {
    let error = DemoError::Io { path: PathBuf::from("/tmp/example"), source: std::io::Error::new(std::io::ErrorKind::NotFound, "missing") };
    assert_eq!(error.to_string(), "failed at /tmp/example: missing");
    assert!(std::error::Error::source(&error).is_some());
}

#[test]
fn tuple_indices_and_from() {
    let error = DemoError::Value(7, 5);
    assert_eq!(error.to_string(), "bad value 7 (limit 5)");
    assert!(std::error::Error::source(&error).is_none());

    let wrapped = DemoError::from(ValueError::TooLarge(9));
    assert_eq!(wrapped.to_string(), "wrapped: too large: 9");
    assert!(std::error::Error::source(&wrapped).is_some());
}

#[test]
fn transparent_forwards_display() {
    let inner = std::io::Error::new(std::io::ErrorKind::NotFound, "gone");
    let error = DemoError::from(inner);
    assert_eq!(error.to_string(), "gone");
}
