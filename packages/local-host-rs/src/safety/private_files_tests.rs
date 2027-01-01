use super::*;

#[test]
fn names_that_mark_a_file_as_private() {
    for name in [
        ".env",
        "conf/.env.local",
        "/home/a/.ssh/config",
        "/Users/a/Library/Application Support/Google/Chrome/Default/Login Data",
        "/Users/a/Library/Application Support/Firefox/Profiles/x/cookies.sqlite",
        "/Users/a/Library/Cookies/Cookies.binarycookies",
        "/Users/a/Library/Keychains/login.keychain-db",
        "/home/a/.config/google-chrome/Default/Cookies",
        "/home/a/.local/share/keyrings/login.keyring",
        "config/secrets.yml",
    ] {
        assert!(is_private_name(Path::new(name)), "{name}");
        assert!(is_private_in_search(Path::new(name)), "{name}");
    }
    for name in ["src/cookies.rs", "src/cookies/mod.rs", "notes.txt"] {
        assert!(!is_private_name(Path::new(name)), "{name}");
    }
    // Asked about by name, but no reason to stop a search of the whole folder.
    for name in [
        "src/tokenizer.rs",
        "docs/password-reset.md",
        ".git/refs/heads/fix-token",
    ] {
        assert!(is_private_name(Path::new(name)), "{name}");
        assert!(!is_private_in_search(Path::new(name)), "{name}");
    }
}

#[test]
fn a_project_named_after_a_secret_is_not_private() {
    let folder = tempfile::tempdir().unwrap();
    let project = folder.path().join("token-service");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join("notes.txt"), "an ordinary note").unwrap();
    for name in [Path::new("notes.txt"), &project.join("notes.txt")] {
        assert_eq!(private_file(&project, name), None, "{name:?}");
    }
    assert_eq!(command_reads(&project, "cat notes.txt"), Reads::Clear);
}

#[test]
fn a_folder_is_walked_the_same_without_ripgrep() {
    let folder = tempfile::tempdir().unwrap();
    std::fs::create_dir(folder.path().join("inner")).unwrap();
    std::fs::write(folder.path().join("inner/notes.txt"), "an ordinary note").unwrap();
    let walk = || {
        walked_reads(
            folder.path(),
            std::iter::once(folder.path().to_path_buf()),
            false,
        )
    };
    assert_eq!(walk(), Reads::Clear);
    std::fs::write(folder.path().join("inner/.env"), "KEY=made-up").unwrap();
    assert!(matches!(walk(), Reads::Private(files) if files.len() == 1));
}

/// A broken `rg` once counted as a folder without private files.
#[test]
fn a_list_that_failed_is_not_an_empty_folder() {
    let folder = tempfile::tempdir().unwrap();
    let run = |script: &str| {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        listed(folder.path(), command)
    };
    assert!(matches!(run("exit 1"), Listed::Failed));
    assert!(matches!(run("exit 0"), Listed::Files(files) if files.is_empty()));
    // One folder it may not open does not undo the rest.
    assert!(matches!(run("printf 'a\\0'; exit 2"), Listed::Files(files) if files.len() == 1));
}
