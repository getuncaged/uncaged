// On Windows, we don't want to display a console window when the application is running in release
// builds. See https://doc.rust-lang.org/reference/runtime.html#the-windows_subsystem-attribute.
#![cfg_attr(feature = "release_bundle", windows_subsystem = "windows")]

use anyhow::Result;
use uncaged_core::channel::{Channel, ChannelConfig, ChannelState, WarpServerConfig};
use uncaged_core::AppId;

// Simple wrapper around uncaged::run() for Warp OSS builds.
fn main() -> Result<()> {
    // A debug build keeps its own settings, database and caches (the `dev`
    // data profile), so running one can't change an installed Uncaged's data
    // (#40). Set WARP_DATA_PROFILE to use another profile, or to an empty value
    // to use the installed app's data on purpose. This runs before any other
    // thread exists.
    if cfg!(debug_assertions) && std::env::var_os("WARP_DATA_PROFILE").is_none() {
        std::env::set_var("WARP_DATA_PROFILE", "dev");
    }
    let mut state = ChannelState::new(
        Channel::Oss,
        ChannelConfig {
            // Up to v0.3.4 this was `dev.uncaged.WarpOss` / `warp-oss.log`; the
            // first launch moves that identity's data (see identity_migration).
            app_id: AppId::new("dev", "uncaged", "Uncaged"),
            logfile_name: "uncaged.log".into(),
            // Fail-closed, not merely gated. Every Warp endpoint points at the
            // RFC 5737 sentinel (192.0.2.0:9), which is guaranteed unroutable,
            // so any egress path we missed — now or after an upstream merge —
            // fails to connect instead of quietly reaching app.warp.dev. Uncaged
            // drives Agent Mode from the local uncaged_engine and needs none of
            // these hosts. See WarpServerConfig::uncaged_sentinel.
            server_config: WarpServerConfig::uncaged_sentinel(),
            autoupdate_config: None,
            mcp_static_config: None,
        },
    );
    if cfg!(debug_assertions) {
        state = state.with_additional_features(uncaged_core::features::DEBUG_FLAGS);
    }
    ChannelState::set(state);

    uncaged::run()
}

// If we're not using an external plist, embed the following as the Info.plist.
#[cfg(all(not(feature = "extern_plist"), target_os = "macos"))]
embed_plist::embed_info_plist_bytes!(r#"
    <?xml version="1.0" encoding="UTF-8"?>
    <!DOCTYPE plist PUBLIC "-//Apple Computer//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
    <plist version="1.0">
    <dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>English</string>
    <key>CFBundleDisplayName</key>
    <string>Uncaged</string>
    <key>CFBundleExecutable</key>
    <string>uncaged</string>
    <key>CFBundleIdentifier</key>
    <string>dev.uncaged.Uncaged</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>Uncaged</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>0.3.10</string>
    <key>LSApplicationCategoryType</key>
    <string>public.app-category.developer-tools</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>UIDesignRequiresCompatibility</key>
    <true/>
    <key>CFBundleURLTypes</key>
    <array><dict><key>CFBundleURLName</key><string>Custom App</string><key>CFBundleURLSchemes</key><array><string>uncagedoss</string><string>uncaged</string></array></dict></array>
    <key>NSHumanReadableCopyright</key>
    <string>© 2026 the Uncaged contributors. Based on Warp © Denver Technologies, Inc.</string>
    </dict>
    </plist>
"#.as_bytes());
