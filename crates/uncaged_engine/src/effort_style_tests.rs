use serde::Deserialize;
use serde_json::json;

use super::{EffortStyle, checked};
use crate::catalog::{PRESETS, Wire};
use crate::claude_thinking::EffortShape;

#[test]
fn each_preset_has_its_backends_style() {
    let default_of = |preset: &str, wire: &str| EffortStyle::preset_default(preset, wire);
    assert_eq!(
        default_of("openrouter", "openai_compatible"),
        Some(EffortStyle::ReasoningObject)
    );
    assert_eq!(
        default_of("anthropic", "anthropic"),
        Some(EffortStyle::OutputConfig)
    );
    for preset in [
        "openai", "groq", "xai", "google", "deepseek", "mistral", "together", "ollama", "lmstudio",
        "custom",
    ] {
        assert_eq!(
            default_of(preset, "openai_compatible"),
            Some(EffortStyle::ReasoningEffort),
            "{preset}"
        );
    }
    for preset in ["claude-code", "codex", "gemini-cli"] {
        assert_eq!(default_of(preset, "cli"), None, "{preset}");
    }
}

#[test]
fn a_config_without_a_style_sends_in_its_servers_preset_style() {
    // A hand-written engine.json or env config names no style: the provider
    // takes the style of the preset its URL matches, as a seeded roster does.
    let request_style = |base_url: &str| {
        EffortStyle::for_request(
            None,
            "openai_compatible",
            EffortStyle::openai_compatible_default(base_url),
        )
    };
    assert_eq!(
        request_style("https://openrouter.ai/api/v1"),
        EffortStyle::ReasoningObject
    );
    assert_eq!(
        request_style("https://api.openai.com/v1"),
        EffortStyle::ReasoningEffort
    );
    assert_eq!(
        request_style("http://gpu:8000/v1"),
        EffortStyle::ReasoningEffort
    );
    // A configured style that fits the wire still wins.
    assert_eq!(
        EffortStyle::for_request(
            Some(EffortStyle::Never),
            "openai_compatible",
            EffortStyle::openai_compatible_default("https://openrouter.ai/api/v1"),
        ),
        EffortStyle::Never
    );
}

#[test]
fn every_preset_default_fits_its_wire() {
    for preset in PRESETS {
        let wire = match preset.wire {
            Wire::Anthropic => "anthropic",
            Wire::OpenAiCompatible => "openai_compatible",
            Wire::Cli => "cli",
        };
        match EffortStyle::preset_default(preset.id, wire) {
            Some(style) => assert!(style.fits(wire), "{}", preset.id),
            None => assert!(EffortStyle::for_wire(wire).is_empty(), "{}", preset.id),
        }
    }
}

#[test]
fn each_wire_offers_only_the_styles_it_can_send() {
    assert_eq!(
        EffortStyle::for_wire("anthropic"),
        [EffortStyle::OutputConfig, EffortStyle::Never]
    );
    assert_eq!(
        EffortStyle::for_wire("openai_compatible"),
        [
            EffortStyle::ReasoningEffort,
            EffortStyle::ReasoningObject,
            EffortStyle::Never
        ]
    );
    assert!(EffortStyle::for_wire("cli").is_empty());
}

#[test]
fn a_connections_own_style_wins_when_it_fits() {
    assert_eq!(
        EffortStyle::resolve(Some(EffortStyle::Never), "custom", "openai_compatible"),
        Some(EffortStyle::Never)
    );
    assert_eq!(
        EffortStyle::resolve(None, "openrouter", "openai_compatible"),
        Some(EffortStyle::ReasoningObject)
    );
    // One the wire can't send falls back to the preset's.
    assert_eq!(
        EffortStyle::resolve(
            Some(EffortStyle::OutputConfig),
            "openai",
            "openai_compatible"
        ),
        Some(EffortStyle::ReasoningEffort)
    );
    assert_eq!(
        EffortStyle::resolve(Some(EffortStyle::Never), "claude-code", "cli"),
        None
    );
    assert_eq!(
        checked(Some(EffortStyle::ReasoningObject), "anthropic", "a"),
        None
    );
    assert_eq!(
        checked(Some(EffortStyle::Never), "anthropic", "a"),
        Some(EffortStyle::Never)
    );
}

#[test]
fn each_style_has_its_shape_and_never_has_none() {
    assert_eq!(
        EffortStyle::ReasoningEffort.shape(),
        Some(EffortShape::ReasoningEffort)
    );
    assert_eq!(
        EffortStyle::ReasoningObject.shape(),
        Some(EffortShape::ReasoningObject)
    );
    assert_eq!(
        EffortStyle::OutputConfig.shape(),
        Some(EffortShape::OutputConfigEffort)
    );
    assert_eq!(EffortStyle::Never.shape(), None);
}

#[test]
fn each_style_puts_its_field_on_the_body() {
    let body_for = |style: EffortStyle| {
        let mut body = json!({ "model": "m" });
        style.insert(&mut body, "high");
        body
    };
    assert_eq!(
        body_for(EffortStyle::ReasoningEffort),
        json!({ "model": "m", "reasoning_effort": "high" })
    );
    assert_eq!(
        body_for(EffortStyle::ReasoningObject),
        json!({ "model": "m", "reasoning": { "effort": "high" } })
    );
    assert_eq!(
        body_for(EffortStyle::OutputConfig),
        json!({ "model": "m", "output_config": { "effort": "high" } })
    );
    assert_eq!(body_for(EffortStyle::Never), json!({ "model": "m" }));
}

#[derive(Deserialize)]
struct Holder {
    #[serde(default, deserialize_with = "super::deserialize_style")]
    effort_style: Option<EffortStyle>,
}

fn load(json: &str) -> Option<EffortStyle> {
    serde_json::from_str::<Holder>(json).unwrap().effort_style
}

#[test]
fn styles_load_by_name_and_round_trip() {
    for style in EffortStyle::ALL {
        let saved = serde_json::to_string(&style).unwrap();
        assert_eq!(saved, format!("\"{}\"", style.key()));
        assert_eq!(load(&format!(r#"{{"effort_style":{saved}}}"#)), Some(style));
        assert_eq!(EffortStyle::from_key(style.key()), Some(style));
    }
    assert_eq!(load("{}"), None);
    assert_eq!(load(r#"{"effort_style":null}"#), None);
}

#[test]
fn a_malformed_style_loads_as_the_presets() {
    for bad in [
        r#"{"effort_style":"reasoning_object"}"#,
        r#"{"effort_style":""}"#,
        r#"{"effort_style":3}"#,
        r#"{"effort_style":true}"#,
        r#"{"effort_style":["never"]}"#,
        r#"{"effort_style":{"kind":"never"}}"#,
    ] {
        assert_eq!(load(bad), None, "{bad}");
    }
}
