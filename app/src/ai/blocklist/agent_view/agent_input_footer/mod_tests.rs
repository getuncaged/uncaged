use std::cell::Cell;
use std::rc::Rc;

use uncaged_agent_api::response_event::stream_finished::{
    ContextWindowSegment, ConversationUsageMetadata,
};
use uncaged_ui::App;

use super::*;
use crate::ai::agent::conversation::AIConversationId;
use crate::ai::agent::AIAgentExchangeId;
use crate::test_util::assert_eventually;
use crate::test_util::terminal::{add_window_with_terminal, initialize_app_for_terminal_view};

/// A footer in a terminal with a new conversation, for a model with this much space.
fn footer_with_conversation(
    app: &mut App,
    usable_input: Option<u32>,
) -> (ViewHandle<AgentInputFooter>, AIConversationId) {
    initialize_app_for_terminal_view(app);
    let terminal = add_window_with_terminal(app, None);
    let footer = terminal.read(app, |view, ctx| {
        view.input().as_ref(ctx).agent_input_footer().clone()
    });
    let conversation_id = start_conversation(app, &footer);
    set_space(app, &footer, usable_input);
    (footer, conversation_id)
}

fn start_conversation(app: &mut App, footer: &ViewHandle<AgentInputFooter>) -> AIConversationId {
    let terminal_view_id = footer.read(app, |footer, _| footer.terminal_view_id);
    BlocklistAIHistoryModel::handle(app).update(app, |history, ctx| {
        let id = history.start_new_conversation(terminal_view_id, false, false, false, ctx);
        history.set_active_conversation_id(id, terminal_view_id, ctx);
        id
    })
}

fn set_space(app: &mut App, footer: &ViewHandle<AgentInputFooter>, usable_input: Option<u32>) {
    footer.update(app, |footer, ctx| {
        footer.active_context = Some(ActiveContext {
            connection_id: "test".into(),
            usable_input,
            reserved_output: 32_000,
            loads_on_demand: false,
        });
        footer.update_context_window_button(ctx);
    });
}

/// A reply finishes, and the conversation then takes `tokens`.
fn finish_reply(app: &mut App, conversation_id: AIConversationId, tokens: u32, reported: u32) {
    let usage = ConversationUsageMetadata {
        context_window_segments: vec![ContextWindowSegment {
            token_count: tokens,
            ..Default::default()
        }],
        total_input_tokens: reported,
        ..Default::default()
    };
    BlocklistAIHistoryModel::handle(app).update(app, |history, ctx| {
        history.update_conversation_cost_and_usage_for_request(
            conversation_id,
            None,
            Vec::new(),
            Some(usage),
            true,
            ctx,
        );
    });
}

fn space_left(app: &App, footer: &ViewHandle<AgentInputFooter>) -> Option<String> {
    footer.read(app, |footer, ctx| footer.context_usage(ctx)?.space_left())
}

fn ring_label(app: &App, footer: &ViewHandle<AgentInputFooter>) -> String {
    footer.read(app, |footer, ctx| {
        footer.context_usage(ctx).unwrap().ring_label()
    })
}

#[test]
fn the_ring_appears_with_the_first_reply_and_says_the_space_left_only_when_low() {
    App::test((), |mut app| async move {
        let _flag = FeatureFlag::ContextWindowUsageV2.override_enabled(true);
        let (footer, conversation_id) = footer_with_conversation(&mut app, Some(100_000));
        let is_shown = |app: &App| {
            footer.read(app, |footer, ctx| {
                footer.render_context_window_usage(ctx).is_some()
            })
        };
        assert!(!is_shown(&app), "nothing is known yet");

        finish_reply(&mut app, conversation_id, 50_000, 48_000);
        set_space(&mut app, &footer, Some(100_000));
        assert!(is_shown(&app));
        assert_eq!(space_left(&app, &footer).as_deref(), Some("~50% left"));
        assert_eq!(ring_label(&app, &footer), "");

        // Another model or limit counts right away, without another reply.
        set_space(&mut app, &footer, Some(60_000));
        assert_eq!(ring_label(&app, &footer), "~17% left");
        set_space(&mut app, &footer, None);
        assert!(is_shown(&app), "to say the window is unknown");
        assert_eq!(ring_label(&app, &footer), "");

        // A CLI agent keeps its own context.
        footer.update(&mut app, |footer, _| footer.active_context = None);
        assert!(!is_shown(&app));
    });
}

/// #167: Settings and the other panes change the connection too.
#[test]
fn the_model_button_is_drawn_again_when_the_connection_changes() {
    App::test((), |mut app| async move {
        let (footer, _) = footer_with_conversation(&mut app, None);
        let selector = footer.read(&app, |footer, _| footer.model_selector.clone());
        let window_id = app.read(|ctx| selector.window_id(ctx));
        let is_due = Rc::new(Cell::new(false));
        let due = is_due.clone();
        let selector_id = selector.id();
        app.on_window_invalidated(window_id, move |window_id, ctx| {
            if ctx.take_updated_views(window_id).contains(&selector_id) {
                due.set(true);
            }
        });
        // What setting the footer up left to draw.
        app.update(|_| {});
        is_due.set(false);

        crate::uncaged::connections_changed();
        assert_eventually!(is_due.get(), "the button still shows the old model");
    });
}

#[test]
fn the_details_open_from_the_ring_and_close_with_escape_or_another_conversation() {
    App::test((), |mut app| async move {
        let _flag = FeatureFlag::ContextWindowUsageV2.override_enabled(true);
        let (footer, conversation_id) = footer_with_conversation(&mut app, Some(100_000));
        finish_reply(&mut app, conversation_id, 50_000, 0);
        let act = |app: &mut App, action: AgentInputFooterAction| {
            footer.update(app, |footer, ctx| footer.handle_action(&action, ctx));
            footer.read(app, |footer, _| footer.context_details_open)
        };
        assert!(act(&mut app, AgentInputFooterAction::ToggleContextDetails));
        assert!(!act(&mut app, AgentInputFooterAction::ToggleContextDetails));
        assert!(act(&mut app, AgentInputFooterAction::ToggleContextDetails));
        assert!(!act(&mut app, AgentInputFooterAction::CloseContextDetails));

        assert!(act(&mut app, AgentInputFooterAction::ToggleContextDetails));
        let closed =
            |app: &mut App| footer.update(app, |footer, ctx| footer.close_context_details(ctx));
        assert!(closed(&mut app), "Escape closes them, and nothing else");
        assert!(!closed(&mut app), "the next one does what it did before");

        assert!(act(&mut app, AgentInputFooterAction::ToggleContextDetails));
        start_conversation(&mut app, &footer);
        assert!(!footer.read(&app, |footer, _| footer.context_details_open));
    });
}

#[test]
fn a_reply_that_is_streaming_doesnt_change_the_context_usage() {
    App::test((), |mut app| async move {
        let _flag = FeatureFlag::ContextWindowUsageV2.override_enabled(true);
        let (footer, conversation_id) = footer_with_conversation(&mut app, None);
        let changes = Rc::new(Cell::new(0));
        app.update(|ctx| {
            let changes = changes.clone();
            ctx.subscribe_to_view(&footer, move |_, event, _| {
                if matches!(event, AgentInputFooterEvent::ContextUsageChanged) {
                    changes.set(changes.get() + 1);
                }
            });
        });
        let terminal_view_id = footer.read(&app, |footer, _| footer.terminal_view_id);
        BlocklistAIHistoryModel::handle(&app).update(&mut app, |_, ctx| {
            ctx.emit(BlocklistAIHistoryEvent::UpdatedStreamingExchange {
                exchange_id: AIAgentExchangeId::new(),
                terminal_view_id,
                conversation_id,
                is_hidden: false,
            });
        });
        assert_eq!(changes.get(), 0);
        finish_reply(&mut app, conversation_id, 1_000, 0);
        assert!(changes.get() > 0);
    });
}
