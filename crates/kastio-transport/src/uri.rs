// SPDX-License-Identifier: MIT OR Apache-2.0

//! The connect URI: `cast://<host>:<port>?b=ws&s=<session id>`.

use kastio_proto::SessionId;

use crate::TransportError;

/// A parsed connect URI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// Host name or IPv4 address.
    pub host: String,
    /// TCP port.
    pub port: u16,
    /// Session id from `s`.
    pub session: SessionId,
}

/// Parses a connect URI. Only the WebSocket binding (`b=ws`) is supported.
///
/// # Errors
///
/// Returns [`TransportError::BadUri`] if any part is missing or malformed.
pub fn parse(uri: &str) -> Result<Target, TransportError> {
    let rest = uri
        .strip_prefix("cast://")
        .ok_or(TransportError::BadUri("scheme must be cast://"))?;
    let (authority, query) = rest
        .split_once('?')
        .ok_or(TransportError::BadUri("query is missing"))?;
    let (host, port) = authority
        .rsplit_once(':')
        .ok_or(TransportError::BadUri("port is missing"))?;
    if host.is_empty() {
        return Err(TransportError::BadUri("host is empty"));
    }
    let port = port
        .parse()
        .map_err(|_| TransportError::BadUri("port is not a number"))?;
    let mut binding = None;
    let mut session = None;
    for pair in query.split('&') {
        match pair.split_once('=') {
            Some(("b", value)) => binding = Some(value),
            Some(("s", value)) => session = Some(value),
            _ => {}
        }
    }
    if binding != Some("ws") {
        return Err(TransportError::BadUri("binding must be b=ws"));
    }
    let session = SessionId::parse(session.ok_or(TransportError::BadUri("s is missing"))?)
        .map_err(|_| TransportError::BadUri("s is not a session id"))?;
    Ok(Target {
        host: host.to_owned(),
        port,
        session,
    })
}

/// Builds the connect URI for a listener at `host:port`.
#[must_use]
pub fn build(host: &str, port: u16, session: &SessionId) -> String {
    format!("cast://{host}:{port}?b=ws&s={}", session.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SID: &str = "3f2a9c0e4b7d1a6f8e5c2b9d0a7f4e1c";

    #[test]
    fn parse_should_read_spec_example() {
        let target = parse(&format!("cast://192.168.0.20:47001?b=ws&s={SID}")).unwrap();
        assert_eq!((target.host.as_str(), target.port), ("192.168.0.20", 47001));
    }

    #[test]
    fn parse_should_accept_parameters_in_any_order() {
        assert!(parse(&format!("cast://h:1?s={SID}&b=ws")).is_ok());
    }

    #[test]
    fn parse_should_reject_other_binding() {
        assert!(parse(&format!("cast://h:1?b=wt&s={SID}")).is_err());
    }

    #[test]
    fn parse_should_reject_missing_session() {
        assert!(parse("cast://h:1?b=ws").is_err());
    }

    #[test]
    fn parse_should_reject_other_scheme() {
        assert!(parse(&format!("ws://h:1?b=ws&s={SID}")).is_err());
    }

    #[test]
    fn parse_should_reject_port_out_of_range() {
        assert!(parse(&format!("cast://h:70000?b=ws&s={SID}")).is_err());
    }

    #[test]
    fn build_should_round_trip_through_parse() {
        let session = SessionId::parse(SID).unwrap();
        let target = parse(&build("10.0.0.2", 47001, &session)).unwrap();
        assert_eq!(target.session, session);
    }
}
