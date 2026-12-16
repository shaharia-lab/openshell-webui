//! One forwarded connection: opening the `ForwardTcp` stream and relaying bytes.

use tonic::{Code, Status};

use crate::forward::{Target, texts};

/// Why a connection ended badly, as a fixed text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForwardError {
    /// Ends the whole forward.
    Stop(&'static str),
    /// Ends this connection only; the forward keeps listening.
    Connection(&'static str),
}

impl ForwardError {
    pub fn stop(text: &'static str) -> Self {
        Self::Stop(text)
    }

    pub fn connection(text: &'static str) -> Self {
        Self::Connection(text)
    }

    pub fn text(&self) -> &'static str {
        match self {
            Self::Stop(t) | Self::Connection(t) => t,
        }
    }
}

/// Classifies a gateway status. The message is read only to recognise an
/// old gateway and is never kept.
pub(crate) fn from_status(status: &Status, target: &Target) -> ForwardError {
    match (status.code(), target) {
        (Code::Unauthenticated, Target::Tcp { .. }) if status.message().contains("authorization_token is required") => {
            ForwardError::stop(texts::OLD_GATEWAY)
        }
        (Code::NotFound, _) => ForwardError::stop(texts::SANDBOX_GONE),
        (Code::FailedPrecondition, _) => ForwardError::stop(texts::REFUSED),
        (Code::Unauthenticated, _) => ForwardError::connection(texts::NOT_AUTHENTICATED),
        _ => ForwardError::connection(texts::CONNECTION_FAILED),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tcp(host: &str, port: u16) -> Target {
        Target::Tcp { host: host.into(), port }
    }

    #[test]
    fn status_classification() {
        let t = tcp("127.0.0.1", 80);
        let c = |s: Status| from_status(&s, &t);
        assert_eq!(
            c(Status::unauthenticated("authorization_token is required")),
            ForwardError::stop(texts::OLD_GATEWAY)
        );
        assert_eq!(c(Status::not_found("sandbox SENTINEL")), ForwardError::stop(texts::SANDBOX_GONE));
        assert_eq!(c(Status::failed_precondition("x")), ForwardError::stop(texts::REFUSED));
        assert_eq!(c(Status::unauthenticated("token expired")), ForwardError::connection(texts::NOT_AUTHENTICATED));
        assert_eq!(c(Status::unavailable("SENTINEL")), ForwardError::connection(texts::CONNECTION_FAILED));
    }
}
