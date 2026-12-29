//! Tests for the auto-fire drain logic that runs from [`super::TerminalView::drain_queued_prompts`].
//!
//! `TerminalView` orchestrates the input editor and the singleton `QueuedQueryModel` on
//! `FinishedReceivingOutput`. The lightweight tests below exercise the per-conversation singleton
//! semantics directly; the heavier tests construct a full `TerminalView` to validate the V2
//! cloud-mode integration paths.
use std::cell::RefCell;
use std::rc::Rc;

use uncaged_ui::{App, SingletonEntity, TypedActionView, ViewContext, ViewHandle};

use super::queued_prompts_panel::{
    QueuedPromptsPanelAction, QueuedPromptsPanelEvent, QueuedPromptsPanelView,
};
use super::TerminalView;
use crate::ai::agent::conversation::AIConversationId;
use crate::ai::agent::ImageContext;
use crate::ai::blocklist::agent_view::AgentViewEntryOrigin;
use crate::ai::blocklist::block::FinishReason;
use crate::ai::blocklist::{
    AutofireAction, BlocklistAIControllerEvent, BlocklistAIHistoryModel, PendingAttachment,
    QueuedQuery, QueuedQueryId, QueuedQueryModel, QueuedQueryOrigin, ResponseStreamId,
};
use crate::features::FeatureFlag;
use crate::terminal::input::{Event as InputEvent, Input};
use crate::test_util::settings::initialize_settings_for_tests;
use crate::test_util::terminal::{
    add_window_with_id_and_terminal, add_window_with_terminal, initialize_app_for_terminal_view,
};
use crate::uncaged::ActiveContext;

fn user_query(text: &str) -> QueuedQuery {
    QueuedQuery::new(text.to_owned(), QueuedQueryOrigin::QueueSlashCommand)
}

fn command_query(text: &str) -> QueuedQuery {
    QueuedQuery::new_command(text.to_owned(), QueuedQueryOrigin::AutoQueueToggle)
}

fn image_attachment(file_name: &str) -> PendingAttachment {
    PendingAttachment::Image(ImageContext {
        data: String::new(),
        mime_type: "image/png".to_owned(),
        file_name: file_name.to_owned(),
        is_figma: false,
    })
}

fn query_with_attachments(text: &str, attachments: Vec<PendingAttachment>) -> QueuedQuery {
    QueuedQuery::new_with_attachments(
        text.to_owned(),
        QueuedQueryOrigin::QueueSlashCommand,
        attachments,
    )
}

/// Mirrors `TerminalView::drain_queued_prompts`' Complete path at the model level: peek the head
/// row's action, then remove the fired row (both `AutofireAction` variants carry the row id).
fn drain_one(
    model: &uncaged_ui::ModelHandle<QueuedQueryModel>,
    app: &mut App,
    conv: AIConversationId,
) -> Option<AutofireAction> {
    model.update(app, |m, ctx| {
        let action = m.peek_autofire(conv);
        if let Some(
            AutofireAction::Submit { query_id, .. }
            | AutofireAction::PopFromEditMode { query_id, .. },
        ) = &action
        {
            m.remove_fired_row(conv, *query_id, ctx);
        }
        action
    })
}

fn enter_agent_view_with_conversation(
    view: &mut TerminalView,
    ctx: &mut ViewContext<TerminalView>,
) -> AIConversationId {
    view.enter_agent_view_for_new_conversation(
        None,
        AgentViewEntryOrigin::Input {
            was_prompt_autodetected: false,
            was_mode_explicitly_chosen: false,
        },
        ctx,
    );
    view.ai_context_model
        .as_ref(ctx)
        .selected_conversation_id(ctx)
        .expect("agent view should select a conversation")
}

/// Returns the queue rows for `view`'s active conversation, looked up against the
/// `QueuedQueryModel` singleton. Empty when no conversation is selected.
fn queue_texts(
    view: &TerminalView,
    ctx: &ViewContext<TerminalView>,
) -> Vec<(String, QueuedQueryOrigin)> {
    let Some(conversation_id) = view
        .ai_context_model
        .as_ref(ctx)
        .selected_conversation_id(ctx)
    else {
        return Vec::new();
    };
    QueuedQueryModel::as_ref(ctx)
        .queue(conversation_id)
        .iter()
        .map(|query| (query.text().to_owned(), query.origin()))
        .collect()
}

fn with_singleton<F>(test: F)
where
    F: FnOnce(App, uncaged_ui::ModelHandle<QueuedQueryModel>, AIConversationId) + 'static,
{
    App::test((), |mut app| async move {
        // `QueuedQueryModel::new` reads and subscribes to `AISettings`, so settings
        // must be registered before it.
        initialize_settings_for_tests(&mut app);
        let _ = app.add_singleton_model(|_| BlocklistAIHistoryModel::new_for_test());
        let model = app.add_singleton_model(QueuedQueryModel::new);
        test(app, model, AIConversationId::new());
    });
}

#[test]
fn complete_drain_pops_head_and_returns_submit_action() {
    // On Complete, the next queued prompt fires via Submit.
    with_singleton(|mut app, model, conv| {
        model.update(&mut app, |m, ctx| {
            m.append(conv, user_query("first"), ctx);
            m.append(conv, user_query("second"), ctx);
        });

        let action = drain_one(&model, &mut app, conv);
        match action {
            Some(AutofireAction::Submit { text, .. }) => assert_eq!(text, "first"),
            other => panic!("expected Submit, got {other:?}"),
        }
        model.read(&app, |m, _| {
            assert_eq!(m.queue(conv).len(), 1);
            assert_eq!(m.queue(conv)[0].text(), "second");
        });
    });
}

#[test]
fn complete_drain_with_first_row_in_edit_mode_returns_pop_from_edit_mode() {
    // When the first row is being edited, drain produces a PopFromEditMode action carrying the
    // row's last-committed text (per spec, NOT any uncommitted live-editor buffer text).
    with_singleton(|mut app, model, conv| {
        let id_a = model.update(&mut app, |m, ctx| m.append(conv, user_query("first"), ctx));
        model.update(&mut app, |m, ctx| {
            m.append(conv, user_query("second"), ctx);
            m.enter_edit_mode(conv, id_a, ctx);
        });

        let action = drain_one(&model, &mut app, conv);
        match action {
            Some(AutofireAction::PopFromEditMode {
                text, is_command, ..
            }) => {
                assert_eq!(text, "first");
                assert!(!is_command);
            }
            other => panic!("expected PopFromEditMode, got {other:?}"),
        }
        // Edit mode is cleared after pop.
        model.read(&app, |m, _| {
            assert_eq!(m.editing_row(conv), None);
            assert_eq!(m.queue(conv).len(), 1);
            assert_eq!(m.queue(conv)[0].text(), "second");
        });
    });
}

#[test]
fn complete_drain_of_edited_command_restores_text_in_shell_mode() {
    // A command row being edited when the agent finishes cleanly is popped into the input in
    // shell mode, so the restored text stays a command rather than being submitted as a prompt.
    App::test((), |mut app| async move {
        initialize_app_for_terminal_view(&mut app);
        let _agent_view = FeatureFlag::AgentView.override_enabled(true);

        let terminal = add_window_with_terminal(&mut app, None);
        // Entering agent view puts the input in agent (AI) mode, so the drain must actively
        // switch it to shell mode for the restored command.
        let conversation_id = terminal.update(&mut app, |view, ctx| {
            view.agent_view_controller().update(ctx, |controller, ctx| {
                controller
                    .try_enter_agent_view(
                        None,
                        AgentViewEntryOrigin::Input {
                            was_prompt_autodetected: false,
                            was_mode_explicitly_chosen: false,
                        },
                        ctx,
                    )
                    .expect("should enter agent view")
            })
        });
        terminal.read(&app, |view, ctx| {
            assert!(view.ai_input_model.as_ref(ctx).is_ai_input_enabled());
        });

        QueuedQueryModel::handle(&app).update(&mut app, |model, ctx| {
            let id = model.append(conversation_id, command_query("echo 1"), ctx);
            model.enter_edit_mode(conversation_id, id, ctx);
        });

        terminal.update(&mut app, |view, ctx| {
            view.drain_queued_prompts(conversation_id, FinishReason::Complete, ctx);
        });

        terminal.read(&app, |view, ctx| {
            assert_eq!(view.input().as_ref(ctx).buffer_text(ctx), "echo 1");
            assert!(!view.ai_input_model.as_ref(ctx).is_ai_input_enabled());
        });
        QueuedQueryModel::handle(&app).read(&app, |model, _| {
            assert!(model.queue(conversation_id).is_empty());
        });
    });
}

#[test]
fn error_drain_of_command_restores_text_in_shell_mode() {
    // On a non-clean finish, the head command is popped into the empty input in shell mode, so a
    // restored command stays a command.
    App::test((), |mut app| async move {
        initialize_app_for_terminal_view(&mut app);
        let _agent_view = FeatureFlag::AgentView.override_enabled(true);

        let terminal = add_window_with_terminal(&mut app, None);
        // The cancel restore path only fires for the conversation the user is viewing; entering
        // agent view makes `conversation_id` active and puts the input in agent (AI) mode.
        let conversation_id = terminal.update(&mut app, |view, ctx| {
            view.agent_view_controller().update(ctx, |controller, ctx| {
                controller
                    .try_enter_agent_view(
                        None,
                        AgentViewEntryOrigin::Input {
                            was_prompt_autodetected: false,
                            was_mode_explicitly_chosen: false,
                        },
                        ctx,
                    )
                    .expect("should enter agent view")
            })
        });

        QueuedQueryModel::handle(&app).update(&mut app, |model, ctx| {
            model.append(conversation_id, command_query("echo 1"), ctx);
        });

        terminal.update(&mut app, |view, ctx| {
            view.drain_queued_prompts(conversation_id, FinishReason::Cancelled, ctx);
        });

        terminal.read(&app, |view, ctx| {
            assert_eq!(view.input().as_ref(ctx).buffer_text(ctx), "echo 1");
            assert!(!view.ai_input_model.as_ref(ctx).is_ai_input_enabled());
        });
        QueuedQueryModel::handle(&app).read(&app, |model, _| {
            assert!(model.queue(conversation_id).is_empty());
        });
    });
}

/// Verifies failed command auto-fire keeps the row queued when the input has a draft.
#[test]
fn complete_drain_keeps_command_row_when_dispatch_fails_with_draft() {
    App::test((), |mut app| async move {
        initialize_app_for_terminal_view(&mut app);

        let terminal = add_window_with_terminal(&mut app, None);
        let terminal_view_id = terminal.read(&app, |view, _| view.view_id);
        let conversation_id =
            BlocklistAIHistoryModel::handle(&app).update(&mut app, |history, ctx| {
                let id = history.start_new_conversation(terminal_view_id, false, false, false, ctx);
                history.set_active_conversation_id(id, terminal_view_id, ctx);
                id
            });
        let query_id = QueuedQueryModel::handle(&app).update(&mut app, |model, ctx| {
            model.append(conversation_id, command_query("echo 1"), ctx)
        });

        terminal.update(&mut app, |view, ctx| {
            view.input().update(ctx, |input, ctx| {
                input.replace_buffer_content("draft in progress", ctx);
            });
            view.drain_queued_prompts(conversation_id, FinishReason::Complete, ctx);
        });

        terminal.read(&app, |view, ctx| {
            assert_eq!(
                view.input().as_ref(ctx).buffer_text(ctx),
                "draft in progress"
            );
        });
        QueuedQueryModel::handle(&app).read(&app, |model, _| {
            let queue = model.queue(conversation_id);
            assert_eq!(queue.len(), 1);
            assert_eq!(queue[0].id(), query_id);
            assert_eq!(queue[0].text(), "echo 1");
            assert!(queue[0].is_command());
        });
    });
}

#[test]
fn complete_drain_with_non_empty_input_preserves_edited_head_row() {
    // The host skips autofire when the queue head is being edited and the input already contains
    // text, which leaves the queued row in place for the next completion.
    with_singleton(|mut app, model, conv| {
        let id_a = model.update(&mut app, |m, ctx| m.append(conv, user_query("first"), ctx));
        model.update(&mut app, |m, ctx| {
            m.append(conv, user_query("second"), ctx);
            m.enter_edit_mode(conv, id_a, ctx);
        });

        let simulated_input_is_non_empty = true;
        if !(simulated_input_is_non_empty
            && model.read(&app, |m, _| m.first_row_is_in_edit_mode(conv)))
        {
            drain_one(&model, &mut app, conv);
        }

        model.read(&app, |m, _| {
            assert_eq!(m.editing_row(conv), Some(id_a));
            assert_eq!(m.queue(conv).len(), 2);
            assert_eq!(m.queue(conv)[0].text(), "first");
            assert_eq!(m.queue(conv)[1].text(), "second");
        });
    });
}

#[test]
fn commit_edit_saves_current_editor_text_for_lrc_row() {
    App::test((), |mut app| async move {
        initialize_app_for_terminal_view(&mut app);
        let _queue_flag = FeatureFlag::QueueSlashCommand.override_enabled(true);

        let terminal = add_window_with_terminal(&mut app, None);
        let terminal_view_id = terminal.read(&app, |view, _| view.view_id);
        let conversation_id =
            BlocklistAIHistoryModel::handle(&app).update(&mut app, |history, ctx| {
                let id = history.start_new_conversation(terminal_view_id, false, false, false, ctx);
                history.set_active_conversation_id(id, terminal_view_id, ctx);
                id
            });
        let query_id = QueuedQueryModel::handle(&app).update(&mut app, |model, ctx| {
            model.append(
                conversation_id,
                QueuedQuery::new(
                    "stale committed".to_owned(),
                    QueuedQueryOrigin::LrcAutoQueue,
                ),
                ctx,
            )
        });
        QueuedQueryModel::handle(&app).update(&mut app, |model, ctx| {
            model.enter_edit_mode(conversation_id, query_id, ctx);
        });

        let queued_prompts_panel = terminal.read(&app, |view, ctx| {
            view.input()
                .as_ref(ctx)
                .queued_prompts_panel()
                .cloned()
                .expect("queue panel should exist")
        });
        queued_prompts_panel.update(&mut app, |panel, ctx| {
            panel.set_edit_buffer_text_for_test("edited before finish", ctx);
            panel.commit_edit(ctx);
        });
        QueuedQueryModel::handle(&app).read(&app, |model, _| {
            let queue = model.queue(conversation_id);
            assert_eq!(queue.len(), 1);
            assert_eq!(queue[0].id(), query_id);
            assert_eq!(queue[0].text(), "edited before finish");
            assert_eq!(model.editing_row(conversation_id), None);
        });
    });
}

#[test]
fn lrc_finish_commits_edited_lrc_row_before_sending() {
    App::test((), |mut app| async move {
        initialize_app_for_terminal_view(&mut app);
        let _queue_flag = FeatureFlag::QueueSlashCommand.override_enabled(true);

        let terminal = add_window_with_terminal(&mut app, None);
        let terminal_view_id = terminal.read(&app, |view, _| view.view_id);
        let conversation_id =
            BlocklistAIHistoryModel::handle(&app).update(&mut app, |history, ctx| {
                let id = history.start_new_conversation(terminal_view_id, false, false, false, ctx);
                history.set_active_conversation_id(id, terminal_view_id, ctx);
                id
            });
        let query_id = QueuedQueryModel::handle(&app).update(&mut app, |model, ctx| {
            model.append(
                conversation_id,
                QueuedQuery::new(
                    "stale committed".to_owned(),
                    QueuedQueryOrigin::LrcAutoQueue,
                ),
                ctx,
            )
        });
        QueuedQueryModel::handle(&app).update(&mut app, |model, ctx| {
            model.enter_edit_mode(conversation_id, query_id, ctx);
        });

        let queued_prompts_panel = terminal.read(&app, |view, ctx| {
            view.input()
                .as_ref(ctx)
                .queued_prompts_panel()
                .cloned()
                .expect("queue panel should exist")
        });
        queued_prompts_panel.update(&mut app, |panel, ctx| {
            panel.set_edit_buffer_text_for_test("edited before finish", ctx);
        });

        let edit_commit_count = Rc::new(RefCell::new(0));
        let edit_commit_count_for_subscription = edit_commit_count.clone();
        app.update(|ctx| {
            ctx.subscribe_to_model(
                &QueuedQueryModel::handle(ctx),
                move |_, event: &crate::ai::blocklist::QueuedQueryEvent, _| {
                    if matches!(
                        event,
                        crate::ai::blocklist::QueuedQueryEvent::EditCommitted { .. }
                    ) {
                        *edit_commit_count_for_subscription.borrow_mut() += 1;
                    }
                },
            );
        });

        let ai_query_count = Rc::new(RefCell::new(0));
        let input = terminal.read(&app, |view, _| view.input().clone());
        let ai_query_count_for_subscription = ai_query_count.clone();
        app.update(|ctx| {
            ctx.subscribe_to_view(&input, move |_, event: &InputEvent, _| {
                if matches!(event, InputEvent::ExecuteAIQuery) {
                    *ai_query_count_for_subscription.borrow_mut() += 1;
                }
            });
        });

        terminal.update(&mut app, |view, ctx| {
            view.send_lrc_queued_prompts(conversation_id, ctx);
        });

        assert_eq!(*edit_commit_count.borrow(), 1);
        assert_eq!(*ai_query_count.borrow(), 1);
        QueuedQueryModel::handle(&app).read(&app, |model, _| {
            assert!(model.queue(conversation_id).is_empty());
        });
    });
}

#[test]
fn complete_drain_with_empty_queue_returns_none() {
    with_singleton(|mut app, model, conv| {
        let action = drain_one(&model, &mut app, conv);
        assert!(action.is_none());
    });
}

#[test]
fn error_or_cancel_drain_pops_front_when_input_is_empty() {
    // On Error/Cancelled with an empty input, the next queued prompt's text is restored to the
    // input by popping it (which the host then writes into the buffer).
    with_singleton(|mut app, model, conv| {
        model.update(&mut app, |m, ctx| {
            m.append(conv, user_query("first"), ctx);
            m.append(conv, user_query("second"), ctx);
        });

        let popped = model.update(&mut app, |m, ctx| m.pop_front(conv, ctx));
        let popped = popped.expect("queue had a head");
        assert_eq!(popped.text(), "first");
        model.read(&app, |m, _| {
            assert_eq!(m.queue(conv).len(), 1);
            assert_eq!(m.queue(conv)[0].text(), "second");
        });
    });
}

#[test]
fn error_or_cancel_drain_leaves_queue_intact_when_input_is_non_empty() {
    // When the input is non-empty, the drain skips popping so the queue remains intact.
    //
    // The host (`TerminalView`) gates the pop on input-empty. We model that here by simply not
    // popping when the simulated input is non-empty, and asserting the queue remains unchanged.
    with_singleton(|mut app, model, conv| {
        model.update(&mut app, |m, ctx| {
            m.append(conv, user_query("first"), ctx);
            m.append(conv, user_query("second"), ctx);
        });

        let simulated_input_is_non_empty = true;
        if !simulated_input_is_non_empty {
            model.update(&mut app, |m, ctx| m.pop_front(conv, ctx));
        }

        model.read(&app, |m, _| {
            assert_eq!(m.queue(conv).len(), 2);
            assert_eq!(m.queue(conv)[0].text(), "first");
        });
    });
}

#[test]
fn enqueue_followup_prompt_appends_compact_and_row_when_v2_is_enabled() {
    // /compact-and follow-ups land in the queue with the CompactAndSlashCommand origin under V2.
    App::test((), |mut app| async move {
        initialize_app_for_terminal_view(&mut app);
        let _agent_view = FeatureFlag::AgentView.override_enabled(true);
        let _queued_prompts_v2 = FeatureFlag::QueuedPromptsV2.override_enabled(true);

        let terminal = add_window_with_terminal(&mut app, None);
        terminal.update(&mut app, |view, ctx| {
            let conversation_id = enter_agent_view_with_conversation(view, ctx);

            view.enqueue_followup_prompt(
                "follow up after summarize".to_owned(),
                QueuedQueryOrigin::CompactAndSlashCommand,
                conversation_id,
                ctx,
            );

            assert_eq!(
                queue_texts(view, ctx),
                vec![(
                    "follow up after summarize".to_owned(),
                    QueuedQueryOrigin::CompactAndSlashCommand
                )]
            );
            assert!(view.pending_user_query_view_id.is_none());
        });
    });
}

#[test]
fn enqueue_followup_prompt_appends_fork_and_compact_row_when_v2_is_enabled() {
    // /fork-and-compact follow-ups land in the queue with the ForkAndCompactSlashCommand origin.
    App::test((), |mut app| async move {
        initialize_app_for_terminal_view(&mut app);
        let _agent_view = FeatureFlag::AgentView.override_enabled(true);
        let _queued_prompts_v2 = FeatureFlag::QueuedPromptsV2.override_enabled(true);

        let terminal = add_window_with_terminal(&mut app, None);
        terminal.update(&mut app, |view, ctx| {
            let conversation_id = enter_agent_view_with_conversation(view, ctx);

            view.enqueue_followup_prompt(
                "work on the forked branch".to_owned(),
                QueuedQueryOrigin::ForkAndCompactSlashCommand,
                conversation_id,
                ctx,
            );

            assert_eq!(
                queue_texts(view, ctx),
                vec![(
                    "work on the forked branch".to_owned(),
                    QueuedQueryOrigin::ForkAndCompactSlashCommand
                )]
            );
        });
    });
}

#[test]
fn enqueue_followup_prompt_uses_supplied_conversation_id_when_v2_is_enabled() {
    // /fork-and-compact passes the newly forked conversation id directly, which can differ from
    // the currently selected conversation. The helper must respect that explicit id.
    App::test((), |mut app| async move {
        initialize_app_for_terminal_view(&mut app);
        let _agent_view = FeatureFlag::AgentView.override_enabled(true);
        let _queued_prompts_v2 = FeatureFlag::QueuedPromptsV2.override_enabled(true);

        let terminal = add_window_with_terminal(&mut app, None);
        terminal.update(&mut app, |view, ctx| {
            let selected_conversation_id = enter_agent_view_with_conversation(view, ctx);
            let other_conversation_id = AIConversationId::new();
            assert_ne!(selected_conversation_id, other_conversation_id);

            view.enqueue_followup_prompt(
                "goes to the forked id".to_owned(),
                QueuedQueryOrigin::ForkAndCompactSlashCommand,
                other_conversation_id,
                ctx,
            );

            assert!(queue_texts(view, ctx).is_empty());
            let other_queue = QueuedQueryModel::as_ref(ctx).queue(other_conversation_id);
            assert_eq!(other_queue.len(), 1);
            assert_eq!(other_queue[0].text(), "goes to the forked id");
            assert_eq!(
                other_queue[0].origin(),
                QueuedQueryOrigin::ForkAndCompactSlashCommand
            );
        });
    });
}

#[test]
fn enqueue_followup_prompt_falls_back_to_pending_block_when_v2_is_disabled() {
    // With V2 off, the helper must call into the legacy send_user_query_after_next_conversation_finished
    // path: no row gets appended to the queue model, and the queued_prompt_callback is armed so the
    // pending-user-query block lifecycle continues to handle the follow-up exactly as today.
    App::test((), |mut app| async move {
        initialize_app_for_terminal_view(&mut app);
        let _agent_view = FeatureFlag::AgentView.override_enabled(true);
        let _queued_prompts_v2 = FeatureFlag::QueuedPromptsV2.override_enabled(false);
        let _pending_user_query_indicator =
            FeatureFlag::PendingUserQueryIndicator.override_enabled(true);

        let terminal = add_window_with_terminal(&mut app, None);
        terminal.update(&mut app, |view, ctx| {
            let conversation_id = enter_agent_view_with_conversation(view, ctx);

            view.enqueue_followup_prompt(
                "legacy follow up".to_owned(),
                QueuedQueryOrigin::CompactAndSlashCommand,
                conversation_id,
                ctx,
            );

            assert!(QueuedQueryModel::as_ref(ctx)
                .queue(conversation_id)
                .is_empty());
            assert!(view.queued_prompt_callback.is_some());
            assert!(view.pending_user_query_view_id.is_some());
        });
    });
}

#[test]
fn complete_drain_after_error_drain_continues_with_next_row() {
    // After an Error/Cancelled drain pops one row and the user later submits successfully, the
    // *next* Complete drain pops the following row.
    with_singleton(|mut app, model, conv| {
        model.update(&mut app, |m, ctx| {
            m.append(conv, user_query("first"), ctx);
            m.append(conv, user_query("second"), ctx);
            m.append(conv, user_query("third"), ctx);
        });

        // Error: input is empty, pop "first" and restore to input.
        let popped = model.update(&mut app, |m, ctx| m.pop_front(conv, ctx));
        assert_eq!(
            popped.map(|q| q.text().to_owned()),
            Some("first".to_owned())
        );

        // Complete: pop "second".
        let action = drain_one(&model, &mut app, conv);
        match action {
            Some(AutofireAction::Submit { text, .. }) => assert_eq!(text, "second"),
            other => panic!("expected Submit(\"second\"), got {other:?}"),
        }

        // Complete again: pop "third".
        let action = drain_one(&model, &mut app, conv);
        match action {
            Some(AutofireAction::Submit { text, .. }) => assert_eq!(text, "third"),
            other => panic!("expected Submit(\"third\"), got {other:?}"),
        }

        // Queue is now empty; the next drain returns None.
        let action = drain_one(&model, &mut app, conv);
        assert!(action.is_none());
    });
}

#[test]
fn drain_is_isolated_per_conversation() {
    // A drain for conversation A must not pop rows from conversation B.
    with_singleton(|mut app, model, conv_a| {
        let conv_b = AIConversationId::new();
        model.update(&mut app, |m, ctx| {
            m.append(conv_a, user_query("a-first"), ctx);
            m.append(conv_b, user_query("b-first"), ctx);
        });

        let action = drain_one(&model, &mut app, conv_a);
        match action {
            Some(AutofireAction::Submit { text, .. }) => assert_eq!(text, "a-first"),
            other => panic!("expected Submit(\"a-first\"), got {other:?}"),
        }
        model.read(&app, |m, _| {
            assert_eq!(m.queue(conv_a).len(), 0);
            assert_eq!(m.queue(conv_b).len(), 1);
            assert_eq!(m.queue(conv_b)[0].text(), "b-first");
        });
    });
}

#[test]
fn send_now_action_emits_row_kind_and_leaves_rows_for_host_to_fire() {
    // Clicking "send now" emits a SendNow event identifying the row and whether it is a command,
    // but leaves the row in the queue so the host can dispatch it and remove it afterward. The
    // locked initial cloud-mode row is rejected by the model (covered by
    // `initial_cloud_mode_head_rejects_user_mutations_and_autofire`) and has its button disabled
    // in the panel, so it needs no separate panel test.
    App::test((), |mut app| async move {
        initialize_app_for_terminal_view(&mut app);

        // The panel keys its queue lookups on the history model's active conversation for its
        // terminal view, so seed one and build the panel as a child of that terminal view.
        let (panel, conversation_id, _) = build_panel_with_active_conversation(&mut app);

        let (prompt_id, command_id) =
            QueuedQueryModel::handle(&app).update(&mut app, |model, ctx| {
                let prompt_id = model.append(conversation_id, user_query("send me now"), ctx);
                let command_id = model.append(conversation_id, command_query("echo 1"), ctx);
                (prompt_id, command_id)
            });

        let send_now_events = Rc::new(RefCell::new(Vec::<(
            AIConversationId,
            QueuedQueryId,
            String,
            bool,
        )>::new()));
        let send_now_events_for_subscription = send_now_events.clone();
        app.update(|ctx| {
            ctx.subscribe_to_view(&panel, move |_, event: &QueuedPromptsPanelEvent, _| {
                if let QueuedPromptsPanelEvent::SendNow {
                    conversation_id,
                    query_id,
                    text,
                    is_command,
                } = event
                {
                    send_now_events_for_subscription.borrow_mut().push((
                        *conversation_id,
                        *query_id,
                        text.clone(),
                        *is_command,
                    ));
                }
            });
        });

        panel.update(&mut app, |panel, ctx| {
            panel.handle_action(&QueuedPromptsPanelAction::SendNow(prompt_id), ctx);
            panel.handle_action(&QueuedPromptsPanelAction::SendNow(command_id), ctx);
        });

        assert_eq!(
            send_now_events.borrow().as_slice(),
            [
                (conversation_id, prompt_id, "send me now".to_owned(), false),
                (conversation_id, command_id, "echo 1".to_owned(), true)
            ]
        );
        // The panel leaves each row in place; the host removes it after firing.
        QueuedQueryModel::handle(&app).read(&app, |model, _| {
            assert_eq!(model.queue(conversation_id).len(), 2);
        });
    });
}

#[test]
fn send_now_disabled_for_all_rows_while_initial_cloud_mode_row_is_present() {
    // While the locked initial cloud-mode prompt sits at the head (cloud environment setup),
    // every queued row's "send now" is disabled — there is no live agent to receive it yet. Once
    // that row is removed (the agent picked up the prompt), the remaining follow-up rows are
    // re-enabled.
    App::test((), |mut app| async move {
        initialize_app_for_terminal_view(&mut app);

        let (panel, conversation_id, _) = build_panel_with_active_conversation(&mut app);

        // The locked initial cloud-mode prompt, plus a follow-up queued during setup.
        let (initial_id, followup_id) =
            QueuedQueryModel::handle(&app).update(&mut app, |model, ctx| {
                let initial_id = model.append(
                    conversation_id,
                    QueuedQuery::new("initial".to_owned(), QueuedQueryOrigin::InitialCloudMode),
                    ctx,
                );
                let followup_id = model.append(conversation_id, user_query("follow up"), ctx);
                (initial_id, followup_id)
            });

        // During setup, both rows' "send now" is disabled.
        panel.read(&app, |panel, ctx| {
            assert_eq!(
                panel.send_now_button_disabled_for_test(initial_id, ctx),
                Some(true)
            );
            assert_eq!(
                panel.send_now_button_disabled_for_test(followup_id, ctx),
                Some(true)
            );
        });

        // The agent picks up the prompt — the locked initial row is removed.
        QueuedQueryModel::handle(&app).update(&mut app, |model, ctx| {
            model.remove_initial_cloud_mode_row(conversation_id, ctx);
        });

        // The remaining follow-up row's "send now" is re-enabled.
        panel.read(&app, |panel, ctx| {
            assert_eq!(
                panel.send_now_button_disabled_for_test(followup_id, ctx),
                Some(false)
            );
        });
    });
}

/// Builds a panel keyed to a fresh terminal view with an active conversation, mirroring the
/// construction the host `Input` performs. Returns the panel, the conversation id, and the
/// host input.
///
/// When the QueueSlashCommand flag is on, the host input already owns a panel for this
/// terminal view, and that panel is returned instead of constructing a second one: two panels
/// on the same terminal view both react to `EditEntered` and fight over edit-editor focus, and
/// the loser's `Blurred` handler commits the edit on the shared model out from under the test.
fn build_panel_with_active_conversation(
    app: &mut App,
) -> (
    ViewHandle<QueuedPromptsPanelView>,
    AIConversationId,
    ViewHandle<Input>,
) {
    let terminal = add_window_with_terminal(app, None);
    let terminal_view_id = terminal.read(app, |view, _| view.view_id);
    let conversation_id = BlocklistAIHistoryModel::handle(app).update(app, |history, ctx| {
        let id = history.start_new_conversation(terminal_view_id, false, false, false, ctx);
        history.set_active_conversation_id(id, terminal_view_id, ctx);
        id
    });
    let input = terminal.read(app, |view, _| view.input.clone());
    if let Some(panel) = input.read(app, |input, _| input.queued_prompts_panel().cloned()) {
        return (panel, conversation_id, input);
    }
    let (suggestions_mode_model, host_editor) = input.read(app, |input, _| {
        (
            input.suggestions_mode_model().clone(),
            input.editor().clone(),
        )
    });
    let cli_subagent_controller =
        terminal.read(app, |view, _| view.cli_subagent_controller.clone());
    let panel = terminal.update(app, |_, ctx| {
        ctx.add_view(move |ctx| {
            QueuedPromptsPanelView::new(
                terminal_view_id,
                suggestions_mode_model,
                cli_subagent_controller,
                host_editor,
                ctx,
            )
        })
    });
    (panel, conversation_id, input)
}

#[test]
fn redetermine_terminal_focus_preserves_focused_queued_prompt_editor() {
    App::test((), |mut app| async move {
        let _queue_flag = FeatureFlag::QueueSlashCommand.override_enabled(true);
        initialize_app_for_terminal_view(&mut app);

        let terminal = add_window_with_terminal(&mut app, None);
        let terminal_view_id = terminal.read(&app, |view, _| view.view_id);
        let conversation_id =
            BlocklistAIHistoryModel::handle(&app).update(&mut app, |history, ctx| {
                let id = history.start_new_conversation(terminal_view_id, false, false, false, ctx);
                history.set_active_conversation_id(id, terminal_view_id, ctx);
                id
            });
        let input = terminal.read(&app, |view, _| view.input.clone());
        let panel = input
            .read(&app, |input, _| input.queued_prompts_panel().cloned())
            .expect("queue flag should create a queued prompts panel");
        let row_id = QueuedQueryModel::handle(&app).update(&mut app, |model, ctx| {
            model.append(conversation_id, user_query("edit me"), ctx)
        });

        panel.update(&mut app, |panel, ctx| {
            panel.handle_action(&QueuedPromptsPanelAction::StartEditingRow(row_id), ctx);
        });
        panel.read(&app, |panel, ctx| {
            assert!(panel.is_inline_edit_editor_focused(ctx));
        });

        terminal.update(&mut app, |view, ctx| {
            assert!(
                !view.redetermine_terminal_focus(ctx),
                "focused queued-prompt edits should hold focus during async focus reconciliation"
            );
        });

        panel.read(&app, |panel, ctx| {
            assert!(panel.is_inline_edit_editor_focused(ctx));
        });
        QueuedQueryModel::handle(&app).read(&app, |model, _| {
            assert_eq!(model.editing_row(conversation_id), Some(row_id));
        });
    });
}

#[test]
fn nonempty_input_gates_only_the_hint() {
    // A non-empty input hides the enter hint but leaves the send-now buttons alone.
    App::test((), |mut app| async move {
        let _queue_flag = FeatureFlag::QueueSlashCommand.override_enabled(true);
        initialize_app_for_terminal_view(&mut app);

        let (panel, conversation_id, input) = build_panel_with_active_conversation(&mut app);
        let row_id = QueuedQueryModel::handle(&app).update(&mut app, |model, ctx| {
            model.append(conversation_id, user_query("send me"), ctx)
        });

        // Default: sendable, hint shown.
        panel.read(&app, |panel, ctx| {
            assert_eq!(
                panel.send_now_button_disabled_for_test(row_id, ctx),
                Some(false)
            );
            assert!(panel.enter_hint_shown_for_test(ctx));
        });

        // Non-empty input: hint hidden, button stays enabled. The panel reads the host
        // editor's emptiness live, so writing into the input buffer is enough.
        input.update(&mut app, |input, ctx| {
            input.replace_buffer_content("draft", ctx);
        });
        panel.read(&app, |panel, ctx| {
            assert_eq!(
                panel.send_now_button_disabled_for_test(row_id, ctx),
                Some(false)
            );
            assert!(!panel.enter_hint_shown_for_test(ctx));
        });
    });
}

#[test]
fn enter_hint_hidden_during_inline_edit_and_for_locked_head() {
    // The enter hint hides while a row is in inline edit mode and while the locked initial
    // cloud-mode prompt sits at the head of the queue.
    App::test((), |mut app| async move {
        let _queue_flag = FeatureFlag::QueueSlashCommand.override_enabled(true);
        initialize_app_for_terminal_view(&mut app);

        let (panel, conversation_id, _) = build_panel_with_active_conversation(&mut app);
        let row_id = QueuedQueryModel::handle(&app).update(&mut app, |model, ctx| {
            model.append(conversation_id, user_query("editable"), ctx)
        });

        panel.read(&app, |panel, ctx| {
            assert!(panel.enter_hint_shown_for_test(ctx));
        });

        // Inline edit hides the hint; cancelling restores it.
        QueuedQueryModel::handle(&app).update(&mut app, |model, ctx| {
            model.enter_edit_mode(conversation_id, row_id, ctx);
        });
        panel.read(&app, |panel, ctx| {
            assert!(!panel.enter_hint_shown_for_test(ctx));
        });
        QueuedQueryModel::handle(&app).update(&mut app, |model, ctx| {
            model.cancel_edit(conversation_id, ctx);
        });
        panel.read(&app, |panel, ctx| {
            assert!(panel.enter_hint_shown_for_test(ctx));
        });

        // A locked initial cloud-mode head row hides the hint.
        QueuedQueryModel::handle(&app).update(&mut app, |model, ctx| {
            model.remove_by_id(conversation_id, row_id, ctx);
            model.append(
                conversation_id,
                QueuedQuery::new("initial".to_owned(), QueuedQueryOrigin::InitialCloudMode),
                ctx,
            );
        });
        panel.read(&app, |panel, ctx| {
            assert!(!panel.enter_hint_shown_for_test(ctx));
        });
    });
}

#[test]
fn multi_cycle_queue_keeps_each_rows_attachments_independent() {
    // attach -> queue -> attach -> queue: each row owns its own attachments, and draining one
    // never disturbs the other's.
    with_singleton(|mut app, model, conv| {
        let first_id = model.update(&mut app, |m, ctx| {
            m.append(
                conv,
                query_with_attachments("first", vec![image_attachment("first.png")]),
                ctx,
            )
        });
        let second_id = model.update(&mut app, |m, ctx| {
            m.append(
                conv,
                query_with_attachments("second", vec![image_attachment("second.png")]),
                ctx,
            )
        });

        model.read(&app, |m, _| {
            assert_eq!(
                m.attachments_for(conv, first_id)[0].file_name(),
                "first.png"
            );
            assert_eq!(
                m.attachments_for(conv, second_id)[0].file_name(),
                "second.png"
            );
        });

        // Drain the first row; the second row's attachments are untouched.
        let action = drain_one(&model, &mut app, conv);
        match action {
            Some(AutofireAction::Submit { text, .. }) => assert_eq!(text, "first"),
            other => panic!("expected Submit, got {other:?}"),
        }
        model.read(&app, |m, _| {
            assert!(m.attachments_for(conv, first_id).is_empty());
            assert_eq!(m.attachments_for(conv, second_id).len(), 1);
            assert_eq!(
                m.attachments_for(conv, second_id)[0].file_name(),
                "second.png"
            );
        });
    });
}

#[test]
fn finish_reason_is_scoped_to_the_finished_conversation() {
    // An orchestration pane hosts the lead and local child conversations in one view, so the
    // most recent block in the pane can belong to a sibling conversation that is still
    // mid-turn. The per-conversation lookup must report the finished conversation's own block
    // as Complete (so its queued prompts drain) and the streaming sibling's as unfinished.
    App::test((), |mut app| async move {
        initialize_app_for_terminal_view(&mut app);
        let terminal = add_window_with_terminal(&mut app, None);
        terminal.update(&mut app, |view, ctx| {
            let finished_block =
                view.insert_dummy_ai_block("review".to_owned(), "done".to_owned(), ctx);
            let finished_conversation = finished_block.as_ref(ctx).conversation_id();
            // Inserted after the finished block, so it is the last block in the pane and
            // masks the pane-global `active_ai_block` / `last_ai_block` lookups.
            let streaming_block = view.insert_dummy_streaming_ai_block("working".to_owned(), ctx);
            let streaming_conversation = streaming_block.as_ref(ctx).conversation_id();
            assert_ne!(finished_conversation, streaming_conversation);

            assert_eq!(
                view.finish_reason_for_conversation(finished_conversation, ctx),
                Some(FinishReason::Complete)
            );
            assert_eq!(
                view.finish_reason_for_conversation(streaming_conversation, ctx),
                None
            );
            // A conversation with no blocks in this pane has no finish reason.
            assert_eq!(
                view.finish_reason_for_conversation(AIConversationId::new(), ctx),
                None
            );
        });
    });
}

#[test]
fn finished_receiving_output_drains_queue_when_sibling_block_masks_turn_end() {
    // End-to-end through the controller-event path: `FinishedReceivingOutput` for a finished
    // conversation must drain that conversation's queue even when a sibling conversation's
    // still-streaming block is the most recent block in the pane (orchestration panes host the
    // lead and local child conversations in one view).
    App::test((), |mut app| async move {
        initialize_app_for_terminal_view(&mut app);
        let terminal = add_window_with_terminal(&mut app, None);
        terminal.update(&mut app, |view, ctx| {
            let finished_block =
                view.insert_dummy_ai_block("review".to_owned(), "done".to_owned(), ctx);
            let finished_conversation = finished_block.as_ref(ctx).conversation_id();
            // Inserted after the finished block, so it is the last block in the pane and
            // masks the pane-global `active_ai_block` / `last_ai_block` lookups.
            let streaming_block = view.insert_dummy_streaming_ai_block("working".to_owned(), ctx);
            let streaming_conversation = streaming_block.as_ref(ctx).conversation_id();
            assert_ne!(finished_conversation, streaming_conversation);

            QueuedQueryModel::handle(ctx).update(ctx, |model, ctx| {
                model.append(finished_conversation, user_query("queued follow up"), ctx);
                model.append(
                    streaming_conversation,
                    user_query("sibling stays queued"),
                    ctx,
                );
            });

            view.handle_ai_controller_event(
                view.ai_controller.clone(),
                &BlocklistAIControllerEvent::FinishedReceivingOutput {
                    stream_id: ResponseStreamId::new_for_test(),
                    conversation_id: finished_conversation,
                },
                ctx,
            );

            // The finished conversation's queued prompt fired; the still-streaming sibling's
            // queue is untouched.
            let model = QueuedQueryModel::as_ref(ctx);
            assert!(model.queue(finished_conversation).is_empty());
            assert_eq!(model.queue(streaming_conversation).len(), 1);
            assert_eq!(
                model.queue(streaming_conversation)[0].text(),
                "sibling stays queued"
            );
        });
    });
}

#[test]
fn a_prompt_that_wont_fit_isnt_lost_and_keeps_the_rows_after_it_waiting() {
    // One held back for its size goes to the empty input with its attachments; while the
    // input has a draft, it stays at the head of the queue.
    App::test((), |mut app| async move {
        initialize_app_for_terminal_view(&mut app);
        let _agent_view = FeatureFlag::AgentView.override_enabled(true);
        let _usage = FeatureFlag::ContextWindowUsageV2.override_enabled(true);

        let terminal = add_window_with_terminal(&mut app, None);
        terminal.update(&mut app, |view, ctx| {
            let conversation_id = enter_agent_view_with_conversation(view, ctx);
            let footer = view.input.as_ref(ctx).agent_input_footer().clone();
            footer.update(ctx, |footer, ctx| {
                let context = ActiveContext {
                    usable_input: Some(1),
                    ..Default::default()
                };
                footer.set_active_context_for_test(Some(context), ctx);
            });
            QueuedQueryModel::handle(ctx).update(ctx, |model, ctx| {
                let first = query_with_attachments("first", vec![image_attachment("a.png")]);
                model.append(conversation_id, first, ctx);
                model.append(conversation_id, user_query("second"), ctx);
            });
            let queued = |view: &TerminalView, ctx: &ViewContext<TerminalView>| {
                queue_texts(view, ctx)
                    .into_iter()
                    .map(|(text, _)| text)
                    .collect::<Vec<_>>()
            };

            view.input.update(ctx, |input, ctx| {
                input.replace_buffer_content("a draft", ctx);
            });
            view.drain_queued_prompts(conversation_id, FinishReason::Complete, ctx);
            assert_eq!(queued(view, ctx), ["first", "second"]);
            assert_eq!(view.input.as_ref(ctx).buffer_text(ctx), "a draft");

            view.input.update(ctx, |input, ctx| {
                input.replace_buffer_content("", ctx);
            });
            view.drain_queued_prompts(conversation_id, FinishReason::Complete, ctx);
            assert_eq!(queued(view, ctx), ["second"]);
            assert_eq!(view.input.as_ref(ctx).buffer_text(ctx), "first");
            let context_model = view.ai_context_model.as_ref(ctx);
            assert_eq!(context_model.pending_attachments().len(), 1);

            // One that fits is sent, and leaves the queue.
            footer.update(ctx, |footer, ctx| {
                footer.set_active_context_for_test(None, ctx);
            });
            view.drain_queued_prompts(conversation_id, FinishReason::Complete, ctx);
            assert!(queued(view, ctx).is_empty());
            assert_eq!(view.input.as_ref(ctx).buffer_text(ctx), "first");
        });
    });
}

#[test]
fn a_prompt_that_wont_fit_comes_back_from_a_cancelled_reply_as_a_message() {
    App::test((), |mut app| async move {
        initialize_app_for_terminal_view(&mut app);
        let _agent_view = FeatureFlag::AgentView.override_enabled(true);
        let _usage = FeatureFlag::ContextWindowUsageV2.override_enabled(true);

        let terminal = add_window_with_terminal(&mut app, None);
        let conversation_id = terminal.update(&mut app, |view, ctx| {
            let conversation_id = enter_agent_view_with_conversation(view, ctx);
            let footer = view.input.as_ref(ctx).agent_input_footer().clone();
            footer.update(ctx, |footer, ctx| {
                let context = ActiveContext {
                    usable_input: Some(1),
                    ..Default::default()
                };
                footer.set_active_context_for_test(Some(context), ctx);
            });
            QueuedQueryModel::handle(ctx).update(ctx, |model, ctx| {
                let first = query_with_attachments("echo one", vec![image_attachment("a.png")]);
                model.append(conversation_id, first, ctx);
            });
            conversation_id
        });

        // It doesn't join what's attached to a draft.
        terminal.update(&mut app, |view, ctx| {
            view.ai_context_model.update(ctx, |model, ctx| {
                model.append_pending_attachments(vec![image_attachment("draft.png")], ctx);
            });
            view.drain_queued_prompts(conversation_id, FinishReason::Cancelled, ctx);
            assert_eq!(queue_texts(view, ctx).len(), 1);
            assert_eq!(view.input.as_ref(ctx).buffer_text(ctx), "");
            view.ai_context_model.update(ctx, |model, ctx| {
                model.clear_pending_attachments(ctx);
            });
            view.input.update(ctx, |input, ctx| {
                input.set_input_mode_terminal(/* steal_focus */ false, ctx);
            });
        });

        // Enter mustn't run it in the shell.
        terminal.update(&mut app, |view, ctx| {
            assert!(!view.ai_input_model.as_ref(ctx).is_ai_input_enabled());
            view.drain_queued_prompts(conversation_id, FinishReason::Cancelled, ctx);
            assert!(queue_texts(view, ctx).is_empty());
        });
        terminal.read(&app, |view, ctx| {
            assert_eq!(view.input.as_ref(ctx).buffer_text(ctx), "echo one");
            let config = view.ai_input_model.as_ref(ctx).input_config();
            assert!(config.input_type.is_ai() && config.is_locked);
            let context_model = view.ai_context_model.as_ref(ctx);
            assert_eq!(context_model.pending_attachments().len(), 1);
        });
    });
}

#[test]
fn a_prompt_that_wont_fit_takes_focus_only_from_its_own_pane() {
    App::test((), |mut app| async move {
        initialize_app_for_terminal_view(&mut app);
        let _agent_view = FeatureFlag::AgentView.override_enabled(true);
        let _usage = FeatureFlag::ContextWindowUsageV2.override_enabled(true);

        let (window_id, terminal) = add_window_with_id_and_terminal(&mut app, None);
        let tips_model = app.add_model(|_| Default::default());
        let other_pane = app.add_typed_action_view(window_id, |ctx| {
            TerminalView::new_for_test(tips_model, None, ctx)
        });
        let conversation_id = terminal.update(&mut app, |view, ctx| {
            let conversation_id = enter_agent_view_with_conversation(view, ctx);
            let footer = view.input.as_ref(ctx).agent_input_footer().clone();
            footer.update(ctx, |footer, ctx| {
                let context = ActiveContext {
                    usable_input: Some(1),
                    ..Default::default()
                };
                footer.set_active_context_for_test(Some(context), ctx);
            });
            conversation_id
        });
        let hold_back = |app: &mut App, origin: QueuedQueryOrigin| {
            terminal.update(app, |view, ctx| {
                view.input.update(ctx, |input, ctx| {
                    input.replace_buffer_content("", ctx);
                });
                QueuedQueryModel::handle(ctx).update(ctx, |model, ctx| {
                    let query = QueuedQuery::new("too long".to_owned(), origin);
                    model.append(conversation_id, query, ctx);
                });
                if origin == QueuedQueryOrigin::LrcAutoQueue {
                    view.send_lrc_queued_prompts(conversation_id, ctx);
                } else {
                    view.drain_queued_prompts(conversation_id, FinishReason::Complete, ctx);
                }
                assert_eq!(view.input.as_ref(ctx).buffer_text(ctx), "too long");
            });
        };

        for origin in [
            QueuedQueryOrigin::QueueSlashCommand,
            QueuedQueryOrigin::LrcAutoQueue,
        ] {
            // The user is typing in the other pane.
            let other_input = other_pane.read(&app, |view, _| view.input.clone());
            other_input.update(&mut app, |input, ctx| input.focus_input_box(ctx));
            let focused = app.focused_view_id(window_id);
            assert!(other_pane.update(&mut app, |_, ctx| ctx.is_self_or_child_focused()));
            hold_back(&mut app, origin);
            assert_eq!(app.focused_view_id(window_id), focused);

            // The user is in this one, but not in its input.
            terminal.update(&mut app, |_, ctx| ctx.focus_self());
            hold_back(&mut app, origin);
            let input = terminal.read(&app, |view, _| view.input.clone());
            assert!(input.update(&mut app, |_, ctx| ctx.is_self_or_child_focused()));
        }
    });
}

#[test]
fn a_prompt_held_back_in_the_background_doesnt_move_focus() {
    App::test((), |mut app| async move {
        initialize_app_for_terminal_view(&mut app);
        let _agent_view = FeatureFlag::AgentView.override_enabled(true);
        let _usage = FeatureFlag::ContextWindowUsageV2.override_enabled(true);

        let (window_id, terminal) = add_window_with_id_and_terminal(&mut app, None);
        let background = terminal.update(&mut app, |view, ctx| {
            enter_agent_view_with_conversation(view, ctx)
        });
        terminal.update(&mut app, |view, ctx| {
            let open = enter_agent_view_with_conversation(view, ctx);
            assert_ne!(open, background);
            let footer = view.input.as_ref(ctx).agent_input_footer().clone();
            footer.update(ctx, |footer, ctx| {
                let context = ActiveContext {
                    usable_input: Some(1),
                    ..Default::default()
                };
                footer.set_active_context_for_test(Some(context), ctx);
            });
            // The open conversation has a held message of its own in the input.
            view.input.update(ctx, |input, ctx| {
                input.replace_buffer_content("too long as well", ctx);
                input.ensure_agent_mode_for_ai_features(true, None, ctx);
                assert!(input.holds_back_input(ctx));
            });
        });
        terminal.update(&mut app, |_, ctx| {
            ctx.focus_self();
            QueuedQueryModel::handle(ctx).update(ctx, |model, ctx| {
                model.append(background, user_query("too long"), ctx);
            });
        });
        let focused = app.focused_view_id(window_id);
        terminal.update(&mut app, |view, ctx| {
            view.drain_queued_prompts(background, FinishReason::Complete, ctx);
            assert_eq!(QueuedQueryModel::as_ref(ctx).queue(background).len(), 1);
        });
        assert_eq!(app.focused_view_id(window_id), focused);
    });
}
