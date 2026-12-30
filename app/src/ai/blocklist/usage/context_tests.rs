use pathfinder_geometry::vector::vec2f;
use uncaged_ui::platform::WindowStyle;
use uncaged_ui::{App, Entity, Presenter, TypedActionView, View, ViewContext, WindowInvalidation};

use super::*;
use crate::view_components::action_button::SecondaryTheme;

fn usage(conversation: u32, usable_input: Option<u32>) -> ContextUsage {
    ContextUsage {
        conversation,
        last_request: Some(55_912),
        usable_input,
        reserved_output: 32_000,
    }
}

#[test]
fn the_space_left_is_a_share_of_the_usable_input() {
    for (conversation, left, is_low) in [
        (1, "~100% left", false),
        (58_000, "~38% left", false),
        (70_079, "~25% left", false),
        (70_080, "~25% left", true),
        (76_000, "~19% left", true),
        (93_440, "~0% left", true),
        (97_000, "~0% left", true),
        (u32::MAX, "~0% left", true),
    ] {
        let usage = usage(conversation, Some(93_440));
        assert_eq!(usage.space_left().as_deref(), Some(left), "{conversation}");
        assert_eq!(usage.is_low(), is_low, "{conversation}");
    }
    // A reply as large as the window leaves nothing.
    assert_eq!(usage(1, Some(0)).space_left().as_deref(), Some("~0% left"));
    let unknown = usage(58_000, None);
    assert_eq!((unknown.used(), unknown.space_left()), (None, None));
    assert!(!unknown.is_low());
}

#[test]
fn the_details_show_only_whats_known() {
    let rows = |usage: ContextUsage| -> Vec<String> {
        usage
            .rows()
            .into_iter()
            .map(|(name, value)| format!("{name}: {value}"))
            .collect()
    };
    assert_eq!(
        rows(usage(58_000, Some(93_440))),
        [
            "Conversation (estimated): ~58,000",
            "Usable input: 93,440",
            "Reserved for output: 32,000",
            "Last request (from provider): 55,912",
        ]
    );
    let unknown = ContextUsage {
        last_request: None,
        ..usage(58_000, None)
    };
    assert_eq!(rows(unknown), ["Conversation (estimated): ~58,000"]);
}

#[test]
fn the_details_say_why_there_is_no_space() {
    let advice = |usable| usage(1, usable).advice().unwrap_or_default();
    assert!(advice(Some(0)).starts_with("The space reserved for output"));
    assert!(advice(None).starts_with("Set this model's context window"));
    // A conversation that has filled the space isn't that.
    assert_eq!(usage(97_000, Some(93_440)).advice(), None);
    assert_eq!(advice(Some(1)), "");
}

struct Details {
    usage: ContextUsage,
    button: ViewHandle<ActionButton>,
}

impl Details {
    fn new(usage: ContextUsage, ctx: &mut ViewContext<Self>) -> Self {
        let button =
            ctx.add_typed_action_view(|_| ActionButton::new("Set context window", SecondaryTheme));
        Self { usage, button }
    }
}

impl Entity for Details {
    type Event = ();
}

impl TypedActionView for Details {
    type Action = ();
}

impl View for Details {
    fn ui_name() -> &'static str {
        "Details"
    }

    fn render(&self, app: &AppContext) -> Box<dyn Element> {
        self.usage.render_details(&self.button, app)
    }
}

#[test]
fn the_details_lay_out_with_every_part_of_the_bar_in_view() {
    App::test((), |mut app| async move {
        app.add_singleton_model(|_| Appearance::mock());
        let width = DETAILS_WIDTH - 2. * (DETAILS_PADDING + 1.);
        for (conversation, usable, reserved, parts) in [
            (58_000, Some(93_440), 32_000, 3),
            (1, Some(4_000_000_000), 1, 3),
            (93_439, Some(93_440), 1, 3),
            (97_000, Some(93_440), 32_000, 2),
            (97_000, Some(0), u32::MAX, 2),
            (58_000, None, 32_000, 0),
        ] {
            let usage = ContextUsage {
                reserved_output: reserved,
                ..usage(conversation, usable)
            };
            let (window_id, details) =
                app.add_window(WindowStyle::NotStealFocus, |ctx| Details::new(usage, ctx));
            let widths: Vec<f32> = app.update(|ctx| {
                let updated = [details.id(), details.as_ref(ctx).button.id()];
                let mut presenter = Presenter::new(window_id);
                presenter.invalidate(
                    WindowInvalidation {
                        updated: updated.into_iter().collect(),
                        ..Default::default()
                    },
                    ctx,
                );
                presenter
                    .build_scene(vec2f(600., 600.), 1., None, ctx)
                    .layers()
                    .flat_map(|layer| &layer.rects)
                    .filter(|rect| rect.bounds.height() == BAR_HEIGHT)
                    .map(|rect| rect.bounds.width())
                    .collect()
            });
            assert_eq!(widths.len(), parts, "{usage:?}: {widths:?}");
            if parts > 0 {
                let gaps = BAR_GAP * (parts - 1) as f32;
                let total: f32 = widths.iter().sum::<f32>() + gaps;
                assert!((total - width).abs() < 0.01, "{usage:?}: {widths:?}");
                assert!(widths.iter().all(|part| *part >= BAR_MIN_PART));
            }
        }
    });
}

#[test]
fn a_message_is_over_only_beyond_the_usable_space() {
    assert_eq!(tokens_over(Some(900), 99, 1_000), None);
    assert_eq!(tokens_over(Some(900), 100, 1_000), None);
    assert_eq!(tokens_over(Some(900), 101, 1_000), Some(1));
    // Alone, as the first message of a conversation.
    assert_eq!(tokens_over(None, 1_000, 1_000), None);
    assert_eq!(tokens_over(None, 1_001, 1_000), Some(1));
    // The reply takes the whole window.
    assert_eq!(tokens_over(None, 5, 0), Some(5));
    assert_eq!(tokens_over(Some(u32::MAX), 5, 0), Some(u32::MAX));
}
