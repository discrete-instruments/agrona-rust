use alloc::string::String;
use core::fmt;
#[cfg(feature = "std")]
use std::error::Error;
#[cfg(feature = "std")]
use std::io;
#[cfg(feature = "std")]
use std::sync::Arc;

/// Error returned when ASCII integer parsing or formatting fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AsciiNumberFormatError(pub String);

impl AsciiNumberFormatError {
    #[inline]
    pub fn new(msg: impl Into<String>) -> Self {
        Self(msg.into())
    }
}

impl fmt::Display for AsciiNumberFormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(feature = "std")]
impl Error for AsciiNumberFormatError {}

/// Error returned by [`crate::concurrent::affinity::ThreadAffinity`] operations.
#[cfg(feature = "std")]
#[derive(Debug)]
pub enum ThreadAffinityError {
    Unsupported,
    InvalidArgument(String),
    OsError {
        tid: i32,
        action: &'static str,
        source: io::Error,
    },
}

#[cfg(feature = "std")]
impl fmt::Display for ThreadAffinityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => f.write_str("Thread affinity is not supported on this platform"),
            Self::InvalidArgument(msg) => f.write_str(msg),
            Self::OsError {
                tid,
                action,
                source,
            } => write!(f, "failed to {action} thread affinity tid={tid}: {source}"),
        }
    }
}

#[cfg(feature = "std")]
impl Error for ThreadAffinityError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::OsError { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// Unified error type for Agrona operations.
#[derive(Debug)]
pub enum AgronaError {
    OutOfBounds(String),
    InvalidArgument(String),
    InvalidState(String),
    Unaligned(String),
    AsciiFormat(AsciiNumberFormatError),
    #[cfg(feature = "std")]
    Io(io::Error),
    #[cfg(feature = "std")]
    Affinity(ThreadAffinityError),
}

impl fmt::Display for AgronaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutOfBounds(msg)
            | Self::InvalidArgument(msg)
            | Self::InvalidState(msg)
            | Self::Unaligned(msg) => f.write_str(msg),
            Self::AsciiFormat(err) => err.fmt(f),
            #[cfg(feature = "std")]
            Self::Io(err) => err.fmt(f),
            #[cfg(feature = "std")]
            Self::Affinity(err) => err.fmt(f),
        }
    }
}

#[cfg(feature = "std")]
impl Error for AgronaError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::AsciiFormat(err) => Some(err),
            Self::Io(err) => Some(err),
            Self::Affinity(err) => Some(err),
            _ => None,
        }
    }
}

impl From<AsciiNumberFormatError> for AgronaError {
    fn from(err: AsciiNumberFormatError) -> Self {
        Self::AsciiFormat(err)
    }
}

#[cfg(feature = "std")]
impl From<io::Error> for AgronaError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

#[cfg(feature = "std")]
impl From<ThreadAffinityError> for AgronaError {
    fn from(err: ThreadAffinityError) -> Self {
        Self::Affinity(err)
    }
}

#[cfg(feature = "std")]
mod std_handlers {
    use super::*;

    /// Callback interface for handling errors without unwinding.
    pub trait ErrorHandler: Send + Sync {
        fn on_error(&self, err: &dyn Error);
    }

    impl<T: ErrorHandler + ?Sized> ErrorHandler for Arc<T> {
        #[inline]
        fn on_error(&self, err: &dyn Error) {
            (**self).on_error(err);
        }
    }

    impl<T: ErrorHandler + ?Sized> ErrorHandler for Box<T> {
        #[inline]
        fn on_error(&self, err: &dyn Error) {
            (**self).on_error(err);
        }
    }

    /// Adapter wrapping a closure as an [`ErrorHandler`].
    pub struct FnErrorHandler<F>(pub F);

    impl<F: Fn(&dyn Error) + Send + Sync> FnErrorHandler<F> {
        #[inline]
        pub fn new(f: F) -> Self {
            Self(f)
        }
    }

    impl<F: Fn(&dyn Error) + Send + Sync> ErrorHandler for FnErrorHandler<F> {
        #[inline]
        fn on_error(&self, err: &dyn Error) {
            (self.0)(err);
        }
    }

    /// Extension of [`ErrorHandler`] that allows delegating to a next handler.
    pub trait DelegatingErrorHandler: ErrorHandler {
        fn set_next(&mut self, next: Arc<dyn ErrorHandler>);
    }

    /// Resource abstraction supporting fallible explicit closing.
    pub trait Closeable {
        type Error: Error + 'static;

        fn close(&mut self) -> Result<(), Self::Error>;
    }

    /// Helpers for closing resources safely while preserving errors.
    pub struct CloseHelper;

    impl CloseHelper {
        /// Closes `resource`, ignoring any error.
        pub fn quiet_close<C: Closeable + ?Sized>(resource: Option<&mut C>) {
            if let Some(res) = resource {
                let _ = res.close();
            }
        }

        /// Closes all resources in `resources`, ignoring any errors.
        pub fn quiet_close_all<'a, C: Closeable + ?Sized + 'a>(
            resources: impl IntoIterator<Item = &'a mut C>,
        ) {
            for res in resources {
                let _ = res.close();
            }
        }

        /// Closes `resource`, returning any error.
        pub fn close<C: Closeable + ?Sized>(resource: Option<&mut C>) -> Result<(), C::Error> {
            match resource {
                Some(res) => res.close(),
                None => Ok(()),
            }
        }

        /// Closes every resource in `resources`, returning all errors collected if any occurred.
        pub fn close_all<'a, C: Closeable + ?Sized + 'a>(
            resources: impl IntoIterator<Item = &'a mut C>,
        ) -> Result<(), Vec<C::Error>> {
            let mut errors = Vec::new();
            for res in resources {
                if let Err(err) = res.close() {
                    errors.push(err);
                }
            }
            if errors.is_empty() {
                Ok(())
            } else {
                Err(errors)
            }
        }

        /// Closes `resource` and forwards any error to `handler`.
        pub fn close_with_handler<C: Closeable + ?Sized>(
            handler: Option<&dyn ErrorHandler>,
            resource: Option<&mut C>,
        ) -> Result<(), AgronaError> {
            if let Some(res) = resource {
                if let Err(err) = res.close() {
                    match handler {
                        Some(h) => h.on_error(&err),
                        None => {
                            return Err(AgronaError::InvalidArgument(format!(
                                "errorHandler is null while closing: {err}"
                            )));
                        }
                    }
                }
            }
            Ok(())
        }

        /// Closes all resources in `resources` and forwards every error to `handler`.
        pub fn close_all_with_handler<'a, C: Closeable + ?Sized + 'a>(
            handler: Option<&dyn ErrorHandler>,
            resources: impl IntoIterator<Item = &'a mut C>,
        ) -> Result<(), AgronaError> {
            let mut missing_handler_errors = Vec::new();
            for res in resources {
                if let Err(err) = res.close() {
                    match handler {
                        Some(h) => h.on_error(&err),
                        None => missing_handler_errors.push(err.to_string()),
                    }
                }
            }
            if missing_handler_errors.is_empty() {
                Ok(())
            } else {
                Err(AgronaError::InvalidArgument(format!(
                    "errorHandler is null; errors: {}",
                    missing_handler_errors.join("; ")
                )))
            }
        }
    }
}

#[cfg(feature = "std")]
pub use std_handlers::{
    CloseHelper, Closeable, DelegatingErrorHandler, ErrorHandler, FnErrorHandler,
};
