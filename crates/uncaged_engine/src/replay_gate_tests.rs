use super::*;

fn check(family: ReplayFamily, wire: GateWire, shape: EffortShape, verdict: Verdict) -> LiveCheck {
    LiveCheck {
        family,
        wire,
        shape,
        verdict,
        host: "test",
    }
}

#[test]
fn openrouter_is_its_own_wire() {
    assert_eq!(
        GateWire::openai_compatible("https://openrouter.ai/api/v1"),
        GateWire::OpenRouter
    );
    assert_eq!(
        GateWire::openai_compatible("https://eu.openrouter.ai/api/v1"),
        GateWire::OpenRouter
    );
    assert_eq!(
        GateWire::openai_compatible("https://openrouter.ai.example.com/v1"),
        GateWire::OpenAiCompatible
    );
    assert_eq!(
        GateWire::openai_compatible("http://localhost:11434/v1"),
        GateWire::OpenAiCompatible
    );
    assert_eq!(GateWire::openai_compatible(""), GateWire::OpenAiCompatible);
}

#[test]
fn models_that_need_replay_are_recognized_by_id_on_any_wire() {
    use GateWire::{Anthropic, OpenAiCompatible, OpenRouter};
    assert_eq!(
        replay_family(Anthropic, "claude-sonnet-4-5"),
        Some(ReplayFamily::Claude)
    );
    assert_eq!(
        replay_family(OpenAiCompatible, "deepseek-reasoner"),
        Some(ReplayFamily::DeepSeek)
    );
    assert_eq!(
        replay_family(OpenAiCompatible, "deepseek-ai/DeepSeek-V3.1"),
        Some(ReplayFamily::DeepSeek)
    );
    assert_eq!(
        replay_family(OpenAiCompatible, "moonshotai/Kimi-K2-Thinking"),
        Some(ReplayFamily::Kimi)
    );
    assert_eq!(
        replay_family(Anthropic, "kimi-k2-thinking"),
        Some(ReplayFamily::Kimi)
    );
    assert_eq!(
        replay_family(OpenRouter, "anthropic/claude-sonnet-4-5"),
        Some(ReplayFamily::Claude)
    );
    // Every model sent effort on OpenRouter is a reasoning model.
    assert_eq!(
        replay_family(OpenRouter, "openai/gpt-5"),
        Some(ReplayFamily::OpenRouterReasoning)
    );
    assert_eq!(replay_family(OpenAiCompatible, "gpt-5"), None);
    assert_eq!(replay_family(OpenAiCompatible, "qwen3:8b"), None);
}

#[test]
fn an_untested_pair_gets_nothing() {
    let shapes = [
        (
            GateWire::Anthropic,
            "claude-opus-4-8",
            EffortShape::OutputConfigEffort,
        ),
        (
            GateWire::OpenAiCompatible,
            "deepseek-reasoner",
            EffortShape::ReasoningEffort,
        ),
        (
            GateWire::OpenAiCompatible,
            "kimi-k2-thinking",
            EffortShape::ReasoningEffort,
        ),
        (
            GateWire::OpenRouter,
            "openai/gpt-5",
            EffortShape::ReasoningEffort,
        ),
    ];
    for (wire, model, shape) in shapes {
        assert!(!allows_with(&[], wire, model, shape), "{model}");
    }
}

#[test]
fn models_that_dont_need_replay_are_never_held_back() {
    for (wire, model, shape) in [
        (
            GateWire::OpenAiCompatible,
            "gpt-5",
            EffortShape::ReasoningEffort,
        ),
        (
            GateWire::OpenAiCompatible,
            "gpt-oss:20b",
            EffortShape::ReasoningEffort,
        ),
        (
            GateWire::OpenAiCompatible,
            "gpt-oss:20b",
            EffortShape::ReasoningObject,
        ),
        (
            GateWire::Anthropic,
            "MiniMax-M2",
            EffortShape::OutputConfigEffort,
        ),
    ] {
        assert!(allows(wire, model, shape), "{model}");
    }
}

#[test]
fn the_reasoning_object_is_untested_on_openrouter_for_every_family() {
    // No live check of `reasoning: {effort}` is recorded yet (#75), so every
    // model sent effort on OpenRouter gets nothing in it.
    for model in [
        "deepseek/deepseek-r1",
        "moonshotai/kimi-k2-thinking",
        "anthropic/claude-sonnet-4.5",
        "openai/gpt-5",
        "qwen/qwen3-235b-a22b",
    ] {
        assert!(
            !allows(GateWire::OpenRouter, model, EffortShape::ReasoningObject),
            "{model}"
        );
    }
}

#[test]
fn a_pass_covers_only_the_family_wire_and_shape_tested() {
    let checks = [check(
        ReplayFamily::Claude,
        GateWire::Anthropic,
        EffortShape::OutputConfigEffort,
        Verdict::Passed,
    )];
    assert!(allows_with(
        &checks,
        GateWire::Anthropic,
        "claude-opus-4-8",
        EffortShape::OutputConfigEffort
    ));
    // Another wire, family or shape isn't covered.
    assert!(!allows_with(
        &checks,
        GateWire::OpenRouter,
        "anthropic/claude-opus-4-8",
        EffortShape::ReasoningEffort
    ));
    assert!(!allows_with(
        &checks,
        GateWire::Anthropic,
        "deepseek-chat",
        EffortShape::OutputConfigEffort
    ));
    assert!(!allows_with(
        &checks,
        GateWire::Anthropic,
        "claude-opus-4-8",
        EffortShape::ReasoningEffort
    ));
}

#[test]
fn a_failed_shape_is_never_used() {
    let checks = [
        check(
            ReplayFamily::DeepSeek,
            GateWire::OpenAiCompatible,
            EffortShape::ReasoningEffort,
            Verdict::Passed,
        ),
        check(
            ReplayFamily::DeepSeek,
            GateWire::OpenAiCompatible,
            EffortShape::ReasoningEffort,
            Verdict::Failed,
        ),
    ];
    assert!(!allows_with(
        &checks,
        GateWire::OpenAiCompatible,
        "deepseek-reasoner",
        EffortShape::ReasoningEffort
    ));
}

#[test]
fn every_recorded_check_names_its_host() {
    for check in LIVE_CHECKS {
        assert!(!check.host.trim().is_empty(), "{check:?}");
    }
}

#[test]
fn every_family_the_gate_holds_has_its_reasoning_replayed() {
    // The hook from #80: a pass can only count where replay covers the format
    // the family sends on that wire. Today every such format is replayed, so the
    // recorded pass (Claude on the Anthropic wire) stands and nothing new opens.
    let pairs = [
        (
            GateWire::Anthropic,
            ReplayFamily::Claude,
            ReasoningFormat::AnthropicThinking,
        ),
        (
            GateWire::Anthropic,
            ReplayFamily::DeepSeek,
            ReasoningFormat::AnthropicThinking,
        ),
        (
            GateWire::OpenRouter,
            ReplayFamily::Kimi,
            ReasoningFormat::ReasoningDetails,
        ),
        (
            GateWire::OpenRouter,
            ReplayFamily::OpenRouterReasoning,
            ReasoningFormat::ReasoningDetails,
        ),
        (
            GateWire::OpenAiCompatible,
            ReplayFamily::DeepSeek,
            ReasoningFormat::ReasoningContent,
        ),
        (
            GateWire::OpenAiCompatible,
            ReplayFamily::Kimi,
            ReasoningFormat::ReasoningContent,
        ),
    ];
    for (wire, family, format) in pairs {
        assert_eq!(
            replay_format(family, wire),
            format,
            "{family:?} on {wire:?}"
        );
        assert!(reasoning::is_replayed(format), "{format:?}");
    }
    assert!(allows(
        GateWire::Anthropic,
        "claude-opus-4-8",
        EffortShape::OutputConfigEffort
    ));
    for (wire, model, shape) in [
        (
            GateWire::OpenAiCompatible,
            "deepseek-reasoner",
            EffortShape::ReasoningEffort,
        ),
        (
            GateWire::OpenAiCompatible,
            "kimi-k2-thinking",
            EffortShape::ReasoningEffort,
        ),
        (
            GateWire::OpenRouter,
            "anthropic/claude-opus-4.8",
            EffortShape::ReasoningObject,
        ),
        (
            GateWire::Anthropic,
            "deepseek-chat",
            EffortShape::OutputConfigEffort,
        ),
    ] {
        assert!(!allows(wire, model, shape), "{model} on {wire:?}");
    }
}
