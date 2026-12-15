use super::*;

fn share() -> Admission {
    Admission::Share {
        id: "0123456789abcdef".to_owned(),
        key: "the-right-key".to_owned(),
    }
}

#[test]
fn a_sandbox_leader_serves_the_client_with_its_key() {
    let rule = share();
    assert_eq!(
        rule.check(Some("the-right-key"), Confinement::Confined),
        Ok(())
    );
    assert_eq!(
        rule.check(Some("the-right-key"), Confinement::Unknown),
        Ok(())
    );
}

#[test]
fn a_sandbox_leader_refuses_a_client_with_another_key_or_none() {
    let rule = share();
    assert!(
        rule.check(Some("another-key"), Confinement::Confined)
            .is_err()
    );
    assert!(rule.check(None, Confinement::Confined).is_err());
    assert!(
        rule.check(None, Confinement::Unconfined).is_err(),
        "an unconfined client has no key, so it gets no sandbox leader"
    );
}

#[test]
fn an_unconfined_leader_refuses_a_confined_client() {
    let rule = Admission::Unconfined;
    assert!(rule.check(None, Confinement::Confined).is_err());
    assert!(
        rule.check(Some("any-key"), Confinement::Confined).is_err(),
        "a key does not open an unconfined leader"
    );
}

#[test]
fn an_unconfined_leader_serves_a_client_it_cannot_call_confined() {
    let rule = Admission::Unconfined;
    assert_eq!(rule.check(None, Confinement::Unconfined), Ok(()));
    assert_eq!(rule.check(None, Confinement::Unknown), Ok(()));
}

#[test]
fn only_a_sandbox_leader_names_a_share() {
    assert_eq!(share().share_id(), Some("0123456789abcdef"));
    assert_eq!(Admission::Unconfined.share_id(), None);
}

#[test]
fn the_debug_forms_withhold_the_key() {
    let rule = format!("{:?}", share());
    assert!(!rule.contains("the-right-key"), "{rule}");
    let key = format!("{:?}", AdmissionKey::new("the-right-key"));
    assert!(!key.contains("the-right-key"), "{key}");
}

#[test]
fn the_key_travels_as_a_plain_string() {
    let json = serde_json::to_string(&AdmissionKey::new("abc")).unwrap();
    assert_eq!(json, "\"abc\"");
    let back: AdmissionKey = serde_json::from_str(&json).unwrap();
    assert_eq!(back.as_str(), "abc");
}
