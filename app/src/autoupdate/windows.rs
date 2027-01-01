use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Result};
use channel_versions::{ReleaseAsset, VersionInfo};
use command::blocking::Command;
use parking_lot::Mutex;
use tempfile::TempPath;
use winreg::enums::HKEY_CURRENT_USER;
use winreg::RegKey;

use super::{github_releases, DownloadReady};
use crate::util::windows::install_dir;

struct Installer {
    // Drop the read handle before the temporary path so Windows can remove it.
    _verified: async_fs::File,
    path: TempPath,
}

static INSTALLER: Mutex<Option<Installer>> = Mutex::new(None);

fn installer_asset<'a>(version: &'a VersionInfo, target: &str) -> Result<&'a ReleaseAsset> {
    let expected = format!("Uncaged-{target}-setup.exe");
    version
        .asset_matching(|name| name == expected)
        .ok_or_else(|| anyhow!("Release {} has no verified {expected}", version.version))
}

// The portable ZIP and a machine-wide install must not be converted into
// a per-user install by the silent installer.
fn installed_for_current_user(dir: &Path) -> bool {
    const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\warp-terminal-oss_is1";
    let Ok(key) = RegKey::predef(HKEY_CURRENT_USER).open_subkey(KEY) else {
        return false;
    };
    let Ok(location) = key.get_value::<String, _>("InstallLocation") else {
        return false;
    };
    matches!(
        (dunce::canonicalize(location), dunce::canonicalize(dir)),
        (Ok(registered), Ok(running)) if registered == running
    )
}

async fn stage_installer(asset: &ReleaseAsset) -> Result<Installer> {
    // Always reserve a fresh, unpredictable path. No part of the file name
    // comes from release metadata, and we never reuse an existing download.
    let path = tempfile::Builder::new()
        .suffix("-setup.exe")
        .tempfile()?
        .into_temp_path();
    let verified = github_releases::download_and_verify(asset, &path).await?;
    Ok(Installer {
        _verified: verified,
        path,
    })
}

pub(super) async fn download_update_and_cleanup(version: &VersionInfo) -> Result<DownloadReady> {
    prepare_update(version, &install_dir()?).await
}

async fn prepare_update(version: &VersionInfo, dir: &Path) -> Result<DownloadReady> {
    if !installed_for_current_user(dir) {
        return Ok(DownloadReady::NeedsAuthorization);
    }
    let target = github_releases::current_target()
        .ok_or_else(|| anyhow!("Unsupported Windows architecture"))?;
    let asset = installer_asset(version, target)?;
    let installer = stage_installer(asset).await?;
    *INSTALLER.lock() = Some(installer);
    Ok(DownloadReady::Yes)
}

const UPDATE_LOG_FILENAME: &str = "warp_update.log";

fn autoupdate_log_file() -> Result<PathBuf> {
    uncaged_logging::log_directory().map(|dir| dir.join(UPDATE_LOG_FILENAME))
}

pub(super) fn relaunch() -> Result<()> {
    let install_dir = install_dir()?;
    if !installed_for_current_user(&install_dir) {
        bail!("Uncaged is no longer installed here for this user");
    }
    let installer = INSTALLER.lock();
    let Some(installer) = installer.as_ref() else {
        bail!("No verified installer");
    };

    let log_arg = match autoupdate_log_file() {
        Ok(dir) => format!("/LOG={}", dir.display()),
        Err(e) => {
            log::warn!("Failed to determine location for autoupdate logs: {e:#}");
            "/LOG".to_string()
        }
    };

    // The Inno Setup install wizard will run without user input. It will re-launch Warp after
    // installing the update files.
    // https://jrsoftware.org/ishelp/index.php?topic=setupcmdline
    Command::new(&installer.path)
        .args([
            // Skip asking the user to confirm.
            "/SP-",
            // Do not prompt the user for anything. Note that we do not use "VERYSILENT" so that a
            // progress bar is still shown. This is useful since the update process may take a few
            // seconds.
            "/SILENT",
            // Do not provide a cancel button on the progress bar page.
            "/NOCANCEL",
            // Indicate that restarting Windows is not necessary.
            "/NORESTART",
            &log_arg,
            "/update=1",
            // Do not forcibly kill Warp via RestartManager. The installer will wait for
            // Warp to exit naturally by polling the single-instance mutex instead.
            "/NOCLOSEAPPLICATIONS",
            &format!("/DIR={}", install_dir.display()),
        ])
        .spawn()?;

    Ok(())
}

#[cfg(test)]
#[path = "windows_tests.rs"]
mod tests;
