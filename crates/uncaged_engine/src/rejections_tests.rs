use std::sync::atomic::{AtomicU32, Ordering};

use super::*;
use crate::model_cache::{CachedDiscovery, load_from, modify_at};

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// An endpoint no other test uses, since saved records share one test cache
/// and this run's records one process-wide list.
fn unique_endpoint() -> String {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    format!("http://gh105-{}-{n}.test/v1", std::process::id())
}

fn target<'a>(endpoint: &'a str, style: Option<&'a str>, model: &'a str) -> Target<'a> {
    Target {
        endpoint,
        wire: "openai_compatible",
        style,
        model,
    }
}

fn field(path: &str) -> RejectedItem {
    RejectedItem::EffortField { path: path.into() }
}

fn value(path: &str, value: &str) -> RejectedItem {
    RejectedItem::EffortValue {
        path: path.into(),
        value: value.into(),
    }
}

fn replay(path: &str) -> RejectedItem {
    RejectedItem::ReplayField { path: path.into() }
}

fn temp_cache() -> std::path::PathBuf {
    let dir = tempfile::tempdir().unwrap().keep();
    dir.join("model_cache.json")
}

#[test]
fn endpoints_are_normalized_to_scheme_host_port_and_path() {
    assert_eq!(
        endpoint_key("openai_compatible", " HTTPS://API.Example.COM:443/v1/ "),
        "https://api.example.com/v1"
    );
    assert_eq!(
        endpoint_key("openai_compatible", "http://localhost:1234/v1/"),
        "http://localhost:1234/v1"
    );
    assert_eq!(
        endpoint_key("openai_compatible", "http://localhost:80"),
        "http://localhost"
    );
    assert_eq!(endpoint_key("anthropic", ""), "https://api.anthropic.com");
    assert_eq!(endpoint_key("openai_compatible", "not a url/"), "not a url");
}

#[test]
fn a_record_matches_its_endpoint_wire_model_and_for_effort_its_style() {
    let endpoint = "http://a.test/v1";
    let style = Some("reasoning_effort");
    let record = Rejection::new(
        target(endpoint, style, "m"),
        value("reasoning_effort", "xhigh"),
    );
    assert!(record.matches(target(endpoint, style, "m"), None));
    assert!(record.matches(
        target(endpoint, style, "m"),
        Some(&value("reasoning_effort", "xhigh"))
    ));
    assert!(!record.matches(
        target(endpoint, style, "m"),
        Some(&value("reasoning_effort", "high"))
    ));
    assert!(!record.matches(target("http://b.test/v1", style, "m"), None));
    assert!(!record.matches(target(endpoint, style, "m2"), None));
    assert!(!record.matches(
        Target {
            wire: "anthropic",
            ..target(endpoint, style, "m")
        },
        None
    ));
    assert!(
        !record.matches(target(endpoint, Some("reasoning"), "m"), None),
        "two styles on one URL stay separate (success 7)"
    );

    // A reasoning-field record applies whatever the style.
    let replayed = Rejection::new(target(endpoint, style, "m"), replay("reasoning_content"));
    assert_eq!(replayed.style, None);
    assert!(replayed.matches(target(endpoint, Some("reasoning"), "m"), None));
    assert!(replayed.matches(target(endpoint, None, "m"), None));
}

#[test]
fn records_round_trip_through_the_cache_file() {
    let path = temp_cache();
    let endpoint = "https://api.anthropic.com";
    let at = Target {
        endpoint,
        wire: "anthropic",
        style: Some("output_config"),
        model: "claude-x",
    };
    let records = [
        Rejection::new(at, field("output_config.effort")),
        Rejection::new(at, value("output_config.effort", "max")),
        Rejection::new(
            at,
            RejectedItem::EffortShape {
                shape: EffortShape::AdaptiveThinking,
            },
        ),
        Rejection::new(at, replay("thinking")),
    ];
    modify_at(&path, |cache| {
        for record in records.iter().cloned() {
            cache.record(record);
        }
    })
    .unwrap();
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(json["rejections"][2]["item"]["kind"], "effort_shape");
    assert_eq!(json["rejections"][2]["item"]["shape"], "adaptive_thinking");
    let loaded = load_from(&path);
    assert_eq!(loaded.rejections, records);
    assert_eq!(loaded.rejections_for(at).count(), 4);

    // Recording an item again replaces its record.
    modify_at(&path, |cache| cache.record(records[0].clone())).unwrap();
    assert_eq!(load_from(&path).rejections.len(), 4);
}

#[test]
fn an_old_cache_loads_without_records_and_a_newer_one_keeps_them() {
    let old =
        r#"{"connections": {"c": {"server": "http://x.test/v1", "effort_unsupported": ["m"]}}}"#;
    let cache: ModelCache = serde_json::from_str(old).unwrap();
    assert!(cache.rejections.is_empty());
    assert!(!cache.connections["c"].router);
    // No records: nothing new is written.
    let json = serde_json::to_value(&cache).unwrap();
    assert!(json.get("rejections").is_none());
    assert!(json["connections"]["c"].get("router").is_none());
}

#[test]
fn a_saved_record_is_seen_after_a_reload_and_forget_removes_exactly_it() {
    // GH100 success 6, storage side.
    let endpoint = unique_endpoint();
    let style = Some("reasoning_effort");
    let at = target(&endpoint, style, "m");
    record(
        Rejection::new(at, value("reasoning_effort", "xhigh")),
        false,
    );
    record(Rejection::new(at, replay("reasoning_content")), false);

    let reloaded = model_cache::load();
    assert_eq!(reloaded.rejections_for(at).count(), 2);
    assert_eq!(lookup(at).len(), 2);

    assert!(forget(at, &value("reasoning_effort", "xhigh")).unwrap());
    assert!(!forget(at, &value("reasoning_effort", "xhigh")).unwrap());
    let left = lookup(at);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].item, replay("reasoning_content"));
}

#[test]
fn a_routed_record_lasts_for_this_run_only() {
    // GH100 success 5x, storage side.
    assert!(routed(true, false, false), "a router connection");
    assert!(
        routed(false, true, false),
        "a server discovery found a router"
    );
    assert!(routed(false, false, true), "an error naming its upstream");
    assert!(!routed(false, false, false));

    let endpoint = unique_endpoint();
    let at = target(&endpoint, Some("reasoning"), "openai/gpt-5");
    record(Rejection::new(at, field("reasoning.effort")), true);
    assert_eq!(lookup(at).len(), 1, "looked up with the saved ones");
    assert_eq!(
        model_cache::load().rejections_for(at).count(),
        0,
        "never written to disk"
    );

    // A restart forgets it.
    forget_session_for(&endpoint);
    assert!(lookup(at).is_empty());

    // Forget removes a routed record too.
    record(Rejection::new(at, field("reasoning.effort")), true);
    assert!(forget(at, &field("reasoning.effort")).unwrap());
    assert!(lookup(at).is_empty());
}

#[test]
fn a_successful_discovery_keeps_records_and_only_a_refresh_clears_its_endpoints() {
    // GH100 product invariant 13: `record_success` never touches records.
    let path = temp_cache();
    let endpoint = unique_endpoint();
    let other = unique_endpoint();
    let at = target(&endpoint, Some("reasoning_effort"), "m");
    let elsewhere = target(&other, Some("reasoning_effort"), "m");
    modify_at(&path, |cache| {
        cache.record(Rejection::new(at, field("reasoning_effort")));
        cache.record(Rejection::new(elsewhere, field("reasoning_effort")));
        cache.record_success("c", &endpoint, Vec::new(), 1);
    })
    .unwrap();
    assert_eq!(load_from(&path).rejections.len(), 2);

    record(Rejection::new(at, replay("reasoning_content")), true);
    clear_endpoint(&path, &endpoint).unwrap();
    let cache = load_from(&path);
    assert_eq!(cache.rejections_for(at).count(), 0);
    assert_eq!(cache.rejections_for(elsewhere).count(), 1);
    assert!(lookup_in(&cache, at).is_empty(), "this run's records too");
}

#[test]
fn a_router_found_by_discovery_is_remembered_with_the_entry() {
    let mut cache = ModelCache::default();
    cache.record_success("c", "http://proxy.test/v1", Vec::new(), 1);
    assert!(!cache.is_router("http://proxy.test/v1"));
    cache.set_router("c", "http://proxy.test/v1", true);
    assert!(cache.is_router("http://proxy.test/v1"));
    assert!(!cache.is_router("http://other.test/v1"));
    // A later discovery that finds no router clears it.
    cache.record_success("c", "http://proxy.test/v1", Vec::new(), 2);
    assert!(!cache.is_router("http://proxy.test/v1"));
    assert_eq!(
        cache.connections["c"],
        CachedDiscovery {
            server: "http://proxy.test/v1".into(),
            fetched_at: Some(2),
            ..Default::default()
        }
    );
}

#[test]
fn a_record_this_version_cant_read_is_dropped_alone() {
    // GH100 #105 review: a later version's shape, or a hand edit, must not
    // throw away the discovered models with it.
    let json = r#"{
        "connections": {"c": {"server": "http://x.test/v1", "models": [{"id": "m"}]}},
        "rejections": [
            {"endpoint": "http://x.test/v1", "wire": "anthropic", "model": "m", "at": 1,
             "item": {"kind": "effort_shape", "shape": "some_later_shape"}},
            {"endpoint": "http://x.test/v1", "wire": "openai_compatible", "model": "m", "at": "soon",
             "item": {"kind": "replay_field", "path": "reasoning_content"}},
            {"endpoint": "http://x.test/v1", "wire": "openai_compatible", "model": "m", "at": 1,
             "item": {"kind": "a_later_kind"}},
            {"endpoint": "http://x.test/v1", "wire": "openai_compatible", "model": "m", "at": 2,
             "item": {"kind": "replay_field", "path": "reasoning_content"}}
        ]
    }"#;
    let cache: ModelCache = serde_json::from_str(json).unwrap();
    assert_eq!(cache.connections["c"].models.len(), 1);
    assert_eq!(cache.rejections.len(), 1);
    assert_eq!(cache.rejections[0].item, replay("reasoning_content"));

    let not_a_list: ModelCache =
        serde_json::from_str(r#"{"connections": {}, "rejections": {"oops": 1}}"#).unwrap();
    assert!(not_a_list.rejections.is_empty());
}
