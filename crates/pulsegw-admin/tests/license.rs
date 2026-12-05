use pulsegw_admin::{check_license, load_license};
use std::io::Write;
use tempfile::NamedTempFile;

#[test]
fn license_valid_and_expired() {
    let mut f = NamedTempFile::new().unwrap();
    writeln!(
        f,
        r#"{{"subject":"acme","expires_at":"2099-01-01","features":["ha"]}}"#
    )
    .unwrap();
    let status = load_license(f.path());
    assert!(status.valid);
    assert_eq!(status.subject.as_deref(), Some("acme"));

    let mut expired = NamedTempFile::new().unwrap();
    writeln!(
        expired,
        r#"{{"subject":"acme","expires_at":"2020-01-01","features":[]}}"#
    )
    .unwrap();
    assert!(check_license(expired.path().to_str().unwrap(), false).is_ok());
    assert!(check_license(expired.path().to_str().unwrap(), true).is_err());
}
