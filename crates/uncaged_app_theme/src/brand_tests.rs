use super::*;

/// The community-themes URLs must all derive from the one slug, so a fork that changes
/// `THEMES_REPO_SLUG` (via the `themes_url!` macro) can trust every link to follow.
/// The updater must read the same repo every other link points at. A fork
/// that repoints `repo_url!` but not the release API would check upstream's
/// releases and offer its users someone else's build.
#[test]
fn release_api_url_tracks_the_repo() {
    assert!(
        LATEST_RELEASE_API_URL.ends_with("/releases/latest"),
        "{LATEST_RELEASE_API_URL} should address the latest release"
    );
    let slug = HOME_URL.trim_start_matches("https://github.com/");
    assert!(
        LATEST_RELEASE_API_URL.contains(slug),
        "{LATEST_RELEASE_API_URL} should target {slug}, the same repo as HOME_URL"
    );
    assert!(RELEASES_URL.starts_with(HOME_URL));
    // Every download host must be GitHub's; this list gates what the updater
    // will fetch, so a typo here is a security hole, not a broken link.
    for host in RELEASE_DOWNLOAD_HOSTS {
        assert!(
            *host == "github.com" || host.ends_with(".githubusercontent.com"),
            "{host} is not a GitHub host"
        );
    }
}

#[test]
fn theme_repo_urls_all_derive_from_one_slug() {
    assert_eq!(THEMES_REPO_SLUG, "getuncaged/uncaged-themes");
    for url in [THEMES_REPO_URL, THEMES_RAW_BASE, THEMES_API_BASE] {
        assert!(
            url.ends_with(THEMES_REPO_SLUG),
            "{url} should end with the slug {THEMES_REPO_SLUG}",
        );
    }
    assert!(THEMES_REPO_URL.starts_with("https://github.com/"));
    assert!(THEMES_RAW_BASE.starts_with("https://raw.githubusercontent.com/"));
    assert!(THEMES_API_BASE.starts_with("https://api.github.com/repos/"));
}

/// The user agent carries the product name and the crate version.
#[test]
fn user_agent_names_the_product() {
    assert!(HTTP_USER_AGENT.starts_with("Uncaged/"));
    assert!(HTTP_USER_AGENT.len() > "Uncaged/".len());
}
