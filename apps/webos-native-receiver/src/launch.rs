// SPDX-License-Identifier: GPL-3.0-or-later

//! Launch parameters. webOS passes a native app one JSON object in `argv[1]`;
//! the phone's parameters (`uri`, `token`) arrive in it, at the top level or
//! under `params`.

use serde_json::Value;

/// What the phone passes when it launches the receiver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchParams {
    /// `cast://host:port?b=ws&s=<session id>`.
    pub uri: String,
    /// Pairing token, base64url.
    pub token: String,
    /// Debugging: how to scale timestamps for NDL (`us`, `ns`, `ms`, `zero`).
    pub pts_unit: String,
}

/// Reads the parameters, or None if the app was opened without a cast.
#[must_use]
pub fn parse(argv1: Option<&str>) -> Option<LaunchParams> {
    let value: Value = serde_json::from_str(argv1?).ok()?;
    let root = if value.get("uri").is_some() {
        &value
    } else {
        value.get("params")?
    };
    let field = |key: &str| root.get(key).and_then(Value::as_str).map(str::to_owned);
    Some(LaunchParams {
        uri: field("uri")?,
        token: field("token")?,
        pts_unit: field("ptsUnit").unwrap_or_else(|| "us".into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_should_read_top_level_fields() {
        let p = parse(Some(
            r#"{"@system_native_app":true,"uri":"cast://h:1?b=ws&s=x","token":"t"}"#,
        ));
        assert_eq!(p.map(|p| p.uri), Some("cast://h:1?b=ws&s=x".into()));
    }

    #[test]
    fn parse_should_read_nested_params() {
        let p = parse(Some(r#"{"nid":"x","params":{"uri":"u","token":"t"}}"#));
        assert_eq!(p.map(|p| p.token), Some("t".into()));
    }

    #[test]
    fn parse_should_default_pts_unit_to_microseconds() {
        assert_eq!(
            parse(Some(r#"{"uri":"u","token":"t"}"#)).map(|p| p.pts_unit),
            Some("us".into())
        );
    }

    #[test]
    fn parse_should_reject_launch_without_cast() {
        assert_eq!(
            parse(Some(r#"{"@system_native_app":true,"nid":"app"}"#)),
            None
        );
    }

    #[test]
    fn parse_should_reject_missing_argument() {
        assert_eq!(parse(None), None);
    }

    #[test]
    fn parse_should_reject_bad_json() {
        assert_eq!(parse(Some("{")), None);
    }
}
