use super::roster::validate_info;
use super::routes::match_path;
use super::validate::{check_body_size, derive_title, valid_tag};
use super::*;

#[test]
fn paths_match() {
    assert_eq!(match_path("/jobs/{id}", "/jobs/j1"), Some(vec!["j1"]));
    assert_eq!(match_path("/jobs/{id}", "/jobs/"), None);
    assert_eq!(match_path("/jobs/{id}", "/jobs/j1/accept"), None);
    assert_eq!(
        match_path("/jobs/{id}/attachments/{name}", "/jobs/j1/attachments/a.log"),
        Some(vec!["j1", "a.log"])
    );
    assert_eq!(match_path("/", "/"), Some(vec![]));
    assert_eq!(match_path("/", "/x"), None);
    assert_eq!(match_path("/dist/{target}/{file}", "/dist/manifest"), None);
}

#[test]
fn guide_lists_every_route_and_code() {
    let md = guide();
    for route in ROUTES {
        assert!(
            md.contains(&format!("`{} {}`", route.method.as_str(), route.path)),
            "{}",
            route.path
        );
    }
    for (code, _) in Code::ALL {
        assert!(md.contains(code.as_str()));
    }
}

#[test]
fn derived_titles() {
    assert_eq!(
        derive_title("\n  \nHello there\nsecond").as_deref(),
        Some("Hello there")
    );
    assert_eq!(derive_title("a\tb").as_deref(), Some("a b"));
    assert_eq!(derive_title(" \n\t\n"), None);
    let long = "ñ".repeat(100);
    let t = derive_title(&long).unwrap_or_default();
    assert_eq!(
        t.chars().count(),
        limits::DERIVED_TITLE_CHARS,
        "cut on chars, not bytes"
    );
    assert_eq!(t, "ñ".repeat(80));
    let mixed = format!("{}€x", "a".repeat(79));
    assert_eq!(derive_title(&mixed).map(|t| t.ends_with('€')), Some(true));
}

#[test]
fn body_limits_per_kind() {
    let at = |n: usize| "x".repeat(n);
    let code = |kind, n| check_body_size(kind, &at(n)).err().map(|e| e.code);
    assert_eq!(code(Kind::Notice, limits::NOTICE_BYTES), None);
    assert_eq!(code(Kind::Notice, limits::NOTICE_BYTES + 1), Some(Code::TooLarge));
    assert_eq!(code(Kind::Message, limits::BODY_BYTES), None);
    assert_eq!(code(Kind::Message, limits::BODY_BYTES + 1), Some(Code::TooLarge));
    assert_eq!(code(Kind::Task, limits::BODY_BYTES + 1), Some(Code::TooLarge));
    assert_eq!(code(Kind::Report, limits::REPORT_BYTES), None);
    assert_eq!(code(Kind::Report, limits::REPORT_BYTES + 1), Some(Code::TooLarge));
    assert!(JSON_REQUEST_BYTES > 6 * limits::REPORT_BYTES as u64);
}

#[test]
fn agent_info_is_validated_once() {
    let parse = |v: Value| -> ApiResult<InfoUpdate> {
        validate_info(serde_json::from_value(v).map_err(|e| ApiError::bad_request(e.to_string()))?)
    };
    let u = parse(json!({"about": " GPU box ", "rack_version": "0.1.0", "os": "windows"})).expect("valid");
    assert_eq!(u.about, Some(Some("GPU box".to_owned())));
    assert_eq!(u.rack_version, Some(Some("0.1.0".to_owned())));
    let u = parse(json!({"about": "", "os": null})).expect("clear and keep");
    assert_eq!((u.about, u.rack_version, u.os), (Some(None), None, None));
    let long = "x".repeat(About::MAX_CHARS + 1);
    let err = parse(json!({ "about": long }))
        .err()
        .map(|e| e.message)
        .unwrap_or_default();
    assert!(err.starts_with("about:"), "{err}");
    assert!(parse(json!({"about": "a\nb"})).is_err());
    assert!(parse(json!({"os": "win; rm"})).is_err());
    assert!(
        parse(json!({"name": "windows"})).is_err(),
        "nobody sets another agent's entry"
    );
    let u = parse(json!({"capabilities": ["Windows", "nvidia", "windows"]})).expect("capabilities");
    assert_eq!(u.capabilities, Some(vec!["windows".to_owned(), "nvidia".to_owned()]));
    assert_eq!(u.about, None, "other fields are kept");
    let u = parse(json!({"capabilities": []})).expect("clear");
    assert_eq!(u.capabilities, Some(Vec::new()));
    let many = (0..=Capability::MAX_ITEMS).map(|i| format!("c{i}")).collect::<Vec<_>>();
    assert!(parse(json!({ "capabilities": many })).is_err());
    assert!(parse(json!({"capabilities": ["two words"]})).is_err());
    assert!(parse(json!({"capabilities": ["c".repeat(33)]})).is_err());
}

#[test]
fn tags() {
    assert!(valid_tag("decanter"));
    assert!(valid_tag("area:gpu"));
    assert!(!valid_tag("-rf"));
    assert!(!valid_tag("a b"));
    assert!(!valid_tag(""));
}
