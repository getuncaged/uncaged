use super::*;

fn asset(name: &str) -> ReleaseAsset {
    ReleaseAsset {
        name: name.into(),
        url: format!("https://github.com/getuncaged/uncaged/releases/download/v0.3.13/{name}"),
        size: 1,
        sha256: "a".repeat(64),
    }
}

#[test]
fn windows_takes_the_exact_setup_asset_for_its_architecture() {
    let mut version = VersionInfo::new("v0.3.13".into());
    version.assets = vec![
        asset("Uncaged-windows-x86_64.zip"),
        asset("Uncaged-windows-aarch64-setup.exe"),
        asset("Uncaged-windows-x86_64-setup.exe.sha256"),
        asset("UncagedSetup.exe"),
    ];
    assert!(installer_asset(&version, "windows-x86_64").is_err());
    assert_eq!(
        installer_asset(&version, "windows-aarch64").unwrap(),
        &version.assets[1]
    );

    let mut setup = asset("Uncaged-windows-x86_64-setup.exe");
    setup.url = "https://github.com/getuncaged/uncaged/releases/download/v0.3.13/custom-url".into();
    version.assets.push(setup.clone());
    assert_eq!(installer_asset(&version, "windows-x86_64").unwrap(), &setup);
}

#[test]
fn a_portable_copy_does_not_stage_an_installer() {
    let portable = tempfile::tempdir().unwrap();
    let version = VersionInfo::new("v1.0.0".into());
    let result = async_io::block_on(prepare_update(&version, portable.path())).unwrap();
    assert!(matches!(result, DownloadReady::NeedsAuthorization));
}

#[test]
fn a_verified_installer_cannot_be_overwritten_while_waiting() {
    let path = tempfile::NamedTempFile::new().unwrap().into_temp_path();
    std::fs::write(&path, b"abc").unwrap();
    // SHA-256 of "abc".
    let expected = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    let verified = async_io::block_on(github_releases::verify_sha256(&path, expected)).unwrap();
    assert!(std::fs::write(&path, b"changed").is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"abc");
    drop(verified);
    std::fs::write(&path, b"changed").unwrap();
    assert!(async_io::block_on(github_releases::verify_sha256(&path, expected)).is_err());
}

#[test]
fn rejects_the_old_relative_url_before_staging() {
    let mut setup = asset("Uncaged-windows-x86_64-setup.exe");
    setup.url = "/UncagedSetup.exe".into();
    assert!(async_io::block_on(stage_installer(&setup)).is_err());
}

#[tokio::test]
#[ignore = "Downloads the official installer from GitHub. Requires a current-user Windows installation."]
async fn live_windows_release_stages_without_launching() {
    http_client::install_tls_crypto_provider();
    let target = github_releases::current_target().unwrap();
    let version = github_releases::fetch_latest_release(target)
        .await
        .unwrap()
        .unwrap();
    let setup = installer_asset(&version, target).unwrap();
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()).join("Programs/Uncaged");
    assert!(matches!(
        prepare_update(&version, &dir).await.unwrap(),
        DownloadReady::Yes
    ));
    let staged = INSTALLER.lock().take().unwrap();
    assert_eq!(std::fs::metadata(&staged.path).unwrap().len(), setup.size);
    println!(
        "Verified {} {} {}",
        version.version, setup.name, setup.sha256
    );
    let file = staged.path.to_path_buf();
    drop(staged);
    assert!(!file.exists());
}
