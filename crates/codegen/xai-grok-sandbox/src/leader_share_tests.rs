use super::*;

fn share(key: &str) -> LeaderShare {
    LeaderShare {
        id: "0123456789abcdef".to_owned(),
        key: key.to_owned(),
    }
}

#[test]
fn the_share_id_names_the_profile_and_the_folder() {
    let here = Path::new("/work/project");
    let id = share_id(&ProfileName::Workspace, here);
    assert_eq!(id.len(), ID_HEX_CHARS);
    assert_eq!(
        id,
        share_id(&ProfileName::Workspace, here),
        "one confinement has one id"
    );
    assert_ne!(
        id,
        share_id(&ProfileName::Strict, here),
        "another profile on the same folder is another confinement"
    );
    assert_ne!(
        id,
        share_id(&ProfileName::Workspace, Path::new("/work/other")),
        "the same profile on another folder is another confinement"
    );
}

#[test]
fn the_first_client_makes_the_key_and_the_next_one_reads_it() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let auth = dir.path().join("leader-auth");
    let first = load_or_create_key(&auth, "aaaa").expect("the first client makes the key");
    let second = load_or_create_key(&auth, "aaaa").expect("the next client reads the key");
    assert_eq!(first, second);
    assert_eq!(first.len(), KEY_BYTES * 2);
    let other = load_or_create_key(&auth, "bbbb").expect("another confinement makes its own key");
    assert_ne!(first, other, "each confinement has its own key");
    let leftovers: Vec<_> = std::fs::read_dir(&auth)
        .expect("the key directory lists")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with('.'))
        .collect();
    assert!(leftovers.is_empty(), "no staged file stays: {leftovers:?}");
}

#[cfg(unix)]
#[test]
fn the_key_file_and_its_directory_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("a temp dir");
    let auth = dir.path().join("leader-auth");
    load_or_create_key(&auth, "aaaa").expect("the key is made");
    let mode = |path: &Path| {
        std::fs::metadata(path)
            .expect("the path exists")
            .permissions()
            .mode()
            & 0o777
    };
    assert_eq!(mode(&auth), 0o700);
    assert_eq!(mode(&key_path(&auth, "aaaa")), 0o600);
}

#[test]
fn a_damaged_key_file_is_not_a_key() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let path = dir.path().join("short");
    std::fs::write(&path, "abc").expect("the file is written");
    assert_eq!(read_key(&path).expect("the file reads"), None);
}

#[test]
fn only_the_exact_key_is_admitted() {
    let share = share("0f0f");
    assert!(share.admits(Some("0f0f")));
    assert!(!share.admits(Some("0f0e")));
    assert!(!share.admits(Some("0f0f0")));
    assert!(!share.admits(Some("")));
    assert!(!share.admits(None));
}

#[test]
fn the_debug_form_withholds_the_key() {
    let text = format!("{:?}", share("secret-key-value"));
    assert!(!text.contains("secret-key-value"), "{text}");
    assert!(text.contains("0123456789abcdef"), "{text}");
}

#[test]
fn the_leader_files_sit_in_the_shares_own_directory() {
    let share = share("0f0f");
    assert!(
        share
            .socket_path()
            .ends_with("sandbox-leaders/0123456789abcdef/leader.sock")
    );
    assert!(
        share
            .log_path()
            .ends_with("sandbox-leaders/0123456789abcdef/leader.log")
    );
}
