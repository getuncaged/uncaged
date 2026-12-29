use super::*;

fn fields(window: &str, output: &str, output_floor: u32) -> LimitFields {
    let text = LimitText {
        window: window.into(),
        output: output.into(),
    };
    let known = KnownLimits {
        output_floor,
        ..Default::default()
    };
    LimitFields::new(&text, 8192, known)
}

/// [`fields`] for a model whose provider reported these limits.
fn reported(window: &str, output: &str, reported: (Option<u32>, Option<u32>)) -> LimitFields {
    let (context_window, max_output) = reported;
    LimitFields {
        known: KnownLimits {
            reported: ModelLimits {
                context_window,
                max_output,
            },
            output_floor: 0,
        },
        ..fields(window, output, 0)
    }
}

#[test]
fn a_field_takes_whole_positive_numbers_however_theyre_grouped() {
    for (text, tokens) in [
        ("", None),
        ("  ", None),
        ("32768", Some(32_768)),
        (" 32,768 ", Some(32_768)),
        ("32 768", Some(32_768)),
        ("4294967295", Some(u32::MAX)),
    ] {
        assert_eq!(parse_tokens(text), Ok(tokens), "{text:?}");
    }
    for text in [
        "0",
        "-1",
        "+5",
        "1.5",
        "32k",
        "32.768",
        "tokens",
        ",",
        "4294967296",
        "٣٢",
    ] {
        assert_eq!(parse_tokens(text), Err(InvalidTokens), "{text:?}");
    }
}

#[test]
fn tokens_are_grouped_by_thousands_and_read_back() {
    for (tokens, text) in [
        (1, "1"),
        (999, "999"),
        (1000, "1,000"),
        (28_672, "28,672"),
        (1_000_000, "1,000,000"),
    ] {
        assert_eq!(format_tokens(tokens), text);
        assert_eq!(parse_tokens(text), Ok(Some(tokens)));
    }
}

#[test]
fn the_window_splits_into_the_conversation_and_the_reply_sent() {
    let budget = |fields: LimitFields| {
        fields
            .budget()
            .map(|budget| (budget.conversation, budget.reply))
    };
    assert_eq!(
        budget(fields("32,768", "4096", 0)),
        Some((28_672, 4096)),
        "the model's own output"
    );
    assert_eq!(
        budget(fields("32768", "", 0)),
        Some((24_576, 8192)),
        "the connection's"
    );
    assert_eq!(
        budget(fields("200000", "4096", 32_000)),
        Some((168_000, 32_000)),
        "raised for thinking"
    );
    assert_eq!(budget(fields("", "4096", 0)), None, "no window");
    assert_eq!(budget(fields("32768", "lots", 0)), None);
}

#[test]
fn an_output_that_fills_the_window_cant_be_saved() {
    let equal = fields("8,192", "", 0);
    assert_eq!(equal.limits(), None);
    assert_eq!(equal.budget(), None);
    assert_eq!(
        fields("8000", "", 0).conflict().as_deref(),
        Some(
            "A maximum output of 8,192 leaves no room for the conversation in a window of 8,000. \
             Raise the window or lower the output."
        )
    );
    // Thinking raises any lower output again, so only the window can change.
    assert_eq!(
        fields("20000", "4096", 32_000).conflict().as_deref(),
        Some(
            "A maximum output of 32,000 leaves no room for the conversation in a window of \
             20,000. Raise the window."
        )
    );
    // One token of room is enough.
    assert_eq!(
        fields("8193", "", 0).limits(),
        Some(ModelLimits {
            context_window: Some(8193),
            max_output: None,
        })
    );
    // With no window there's nothing to fit.
    assert_eq!(
        fields("", "1000000", 0).limits(),
        Some(ModelLimits {
            context_window: None,
            max_output: Some(1_000_000),
        })
    );
    // Text that isn't a number says so itself.
    for unreadable in [fields("x", "4096", 0), fields("8000", "x", 0)] {
        assert_eq!(unreadable.limits(), None);
        assert_eq!(unreadable.conflict(), None);
    }
}

#[test]
fn each_note_says_where_the_value_comes_from() {
    let note = |note: LimitNote| (note.text, note.is_error, note.can_reset);
    let text = |text: &str| text.to_string();
    let unset = fields("", "", 0);
    assert_eq!(
        note(unset.window_note()),
        (
            text("Not set. Enter the size your server uses."),
            false,
            false
        )
    );
    assert_eq!(
        note(unset.output_note()),
        (
            text("Connection default. Includes reasoning."),
            false,
            false
        )
    );
    let set = fields("32768", "4096", 0);
    assert_eq!(note(set.window_note()), (text("Set by you."), false, true));
    assert_eq!(
        note(set.output_note()),
        (text("Set by you. Includes reasoning."), false, true)
    );
    let raised = text("Sent as 32,000, the least this model gets while thinking.");
    assert_eq!(
        note(fields("", "4096", 32_000).output_note()),
        (raised.clone(), false, true)
    );
    assert_eq!(
        note(fields("", "", 32_000).output_note()),
        (raised, false, false)
    );
    assert_eq!(
        note(fields("", "64000", 32_000).output_note()).0,
        "Set by you. Includes reasoning."
    );
    let invalid = fields("x", "0", 32_000);
    for invalid in [invalid.window_note(), invalid.output_note()] {
        assert_eq!(note(invalid), (text(NOT_A_NUMBER), true, true));
    }
}

#[test]
fn a_detected_window_is_used_until_the_user_sets_one_and_never_blocks_save() {
    let budget = |fields: LimitFields| {
        fields
            .budget()
            .map(|budget| (budget.conversation, budget.reply))
    };
    let unset = ModelLimits::default();
    let detected = reported("", "", (Some(32_768), None));
    assert_eq!(detected.window_note().text, "Detected.");
    assert!(!detected.window_note().can_reset);
    assert_eq!(budget(detected), Some((24_576, 8192)));
    assert_eq!(detected.limits(), Some(unset), "it isn't saved as theirs");

    let set = reported("40000", "", (Some(32_768), None));
    assert_eq!(set.window_note().text, "Set by you. Detected: 32,768.");
    assert!(set.window_note().can_reset);
    assert_eq!(budget(set), Some((31_808, 8192)));

    // Such as Ollama's own 4,096 against the default output.
    let tight = reported("", "", (Some(4096), None));
    assert_eq!(tight.limits(), Some(unset));
    assert_eq!(tight.conflict(), None);
    assert_eq!(tight.budget(), None);
    assert_eq!(
        tight.window_note(),
        LimitNote {
            text: "Detected. The maximum output leaves no room for the conversation.".into(),
            is_error: false,
            can_reset: false,
        }
    );
    // One the user set still does.
    assert_eq!(reported("4096", "", (Some(4096), None)).limits(), None);
}

#[test]
fn an_output_over_the_providers_maximum_is_noted_and_saved_as_it_is() {
    let over = "Sent as 200,000. The provider allows 128,000, so requests may fail.";
    let fields = reported("", "200000", (None, Some(128_000)));
    assert_eq!(fields.output_note().text, over);
    assert!(!fields.output_note().is_error);
    assert!(fields.output_note().can_reset);
    assert_eq!(
        fields.limits(),
        Some(ModelLimits {
            context_window: None,
            max_output: Some(200_000),
        })
    );
    assert_eq!(
        reported("", "128000", (None, Some(128_000)))
            .output_note()
            .text,
        "Set by you. Includes reasoning."
    );
    // The connection's default can be over it too.
    let default = reported("", "", (None, Some(4096))).output_note();
    assert_eq!(
        default.text,
        "Sent as 8,192. The provider allows 4,096, so requests may fail."
    );
    assert!(!default.can_reset);
}

#[test]
fn the_default_output_is_the_standard_one_while_empty() {
    assert_eq!(DefaultOutput::text_for(8192, 8192), "");
    assert_eq!(DefaultOutput::text_for(0, 8192), "");
    assert_eq!(DefaultOutput::text_for(20_000, 8192), "20,000");
    let empty = DefaultOutput::new(" ", 8192);
    assert_eq!(empty.tokens(), Some(8192));
    assert!(!empty.note().can_reset);
    let set = DefaultOutput::new("20,000", 8192);
    assert_eq!(set.tokens(), Some(20_000));
    assert!(set.note().can_reset && !set.note().is_error);
    let invalid = DefaultOutput::new("lots", 8192);
    assert_eq!(invalid.tokens(), None);
    assert!(invalid.note().is_error);
}
