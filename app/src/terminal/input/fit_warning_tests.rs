use std::cell::Cell;
use std::rc::Rc;

use settings::Setting as _;
use uncaged_agent_api::response_event::stream_finished::{
    ContextWindowSegment, ConversationUsageMetadata,
};
use uncaged_core::execution_mode::ExecutionMode;
use uncaged_core::features::FeatureFlag;
use uncaged_ui::{App, ModelHandle};

use super::*;
use crate::ai::agent::conversation::ConversationStatus;
use crate::ai::blocklist::{
    BlocklistAIContextModel, BlocklistAIControllerEvent, InputTypeAutoDetectionSource,
    PendingAttachment, PendingFile, QueuedQuery, QueuedQueryOrigin,
};
use crate::search::slash_command_menu::static_commands::commands;
use crate::settings::AISettings;
use crate::terminal::input::slash_commands::SlashCommandTrigger;
use crate::terminal::input::tests::{
    add_window_with_bootstrapped_terminal, completed_command, initialize_app,
};
use crate::terminal::model::block::BlockId;
use crate::terminal::view::queued_prompts_panel::QueuedPromptsPanelAction;
use crate::terminal::TerminalView;
use crate::test_util::terminal::{add_window_with_terminal, initialize_app_for_terminal_view};
use crate::uncaged::{message_tokens, ActiveContext};

const CONVERSATION: u32 = 50_000;
const MESSAGE: &str = "Explain what this project does";

struct Fixture {
    terminal: ViewHandle<TerminalView>,
    input: ViewHandle<Input>,
    conversation_id: AIConversationId,
    /// Messages sent to the model.
    sent: Rc<Cell<usize>>,
}

impl Fixture {
    /// An open conversation that takes [`CONVERSATION`] tokens.
    fn new(app: &mut App) -> Self {
        initialize_app_for_terminal_view(app);
        let terminal = add_window_with_terminal(app, None);
        Self::in_terminal(app, terminal)
    }

    fn in_terminal(app: &mut App, terminal: ViewHandle<TerminalView>) -> Self {
        let input = terminal.read(app, |view, _| view.input().clone());
        let sent = Rc::new(Cell::new(0));
        let controller = terminal.read(app, |view, _| view.ai_controller().clone());
        app.update(|ctx| {
            let sent = sent.clone();
            ctx.subscribe_to_model(&controller, move |_, event, _| {
                if matches!(event, BlocklistAIControllerEvent::SentRequest { .. }) {
                    sent.set(sent.get() + 1);
                }
            });
        });
        terminal.update(app, |view, ctx| {
            view.enter_agent_view_for_new_conversation(None, typed(), ctx);
        });
        let conversation_id = input.read(app, |input, ctx| {
            input.selected_conversation_id(ctx).expect("a conversation")
        });
        let fixture = Self {
            terminal,
            input,
            conversation_id,
            sent,
        };
        fixture.finish_reply(app, CONVERSATION);
        fixture
    }

    /// A reply finishes, and the conversation then takes `tokens`.
    fn finish_reply(&self, app: &mut App, tokens: u32) {
        let usage = ConversationUsageMetadata {
            context_window_segments: vec![ContextWindowSegment {
                token_count: tokens,
                ..Default::default()
            }],
            ..Default::default()
        };
        BlocklistAIHistoryModel::handle(app).update(app, |history, ctx| {
            history.update_conversation_cost_and_usage_for_request(
                self.conversation_id,
                None,
                Vec::new(),
                Some(usage),
                true,
                ctx,
            );
        });
    }

    /// The model, or its limits, change to ones with this much space.
    fn set_space(&self, app: &mut App, usable_input: Option<u32>) {
        let footer = self
            .input
            .read(app, |input, _| input.agent_input_footer().clone());
        footer.update(app, |footer, ctx| {
            let context = ActiveContext {
                usable_input,
                ..Default::default()
            };
            footer.set_active_context_for_test(Some(context), ctx);
        });
    }

    /// The last message sent to the conversation.
    fn last_sent(&self, app: &App) -> Option<String> {
        BlocklistAIHistoryModel::handle(app).read(app, |history, _| {
            history
                .conversation(&self.conversation_id)?
                .latest_user_query()
        })
    }

    fn context_model(&self, app: &App) -> ModelHandle<BlocklistAIContextModel> {
        self.input
            .read(app, |input, _| input.ai_context_model.clone())
    }

    fn set_status(&self, app: &mut App, status: ConversationStatus) {
        let terminal_view_id = self.terminal.id();
        BlocklistAIHistoryModel::handle(app).update(app, |history, ctx| {
            history.update_conversation_status(terminal_view_id, self.conversation_id, status, ctx);
        });
    }

    /// A command the user ran, whose output goes with the next message.
    fn run_command(&self, app: &mut App) {
        self.terminal.update(app, |view, ctx| {
            let block_id = {
                let mut model = view.model.lock();
                model.simulate_block("make", &"a line of output\r\n".repeat(50));
                model
                    .block_list()
                    .last_non_hidden_block()
                    .unwrap()
                    .id()
                    .clone()
            };
            view.ai_context_model().clone().update(ctx, |model, _| {
                model.auto_attach_block_for_test(block_id);
                assert!(!model.attached_texts().is_empty());
            });
        });
    }

    fn mode(&self, app: &App) -> InputConfig {
        self.input.read(app, |input, ctx| {
            input.ai_input_model.as_ref(ctx).input_config()
        })
    }

    fn open_conversation(&self, app: &mut App, id: Option<AIConversationId>) {
        self.terminal.update(app, |view, ctx| match id {
            Some(id) => view.enter_agent_view_for_conversation(None, typed(), id, ctx),
            None => view.enter_agent_view_for_new_conversation(None, typed(), ctx),
        });
    }

    fn write(&self, app: &mut App, text: &str) {
        self.input.update(app, |input, ctx| {
            input.replace_buffer_content(text, ctx);
            input.ensure_agent_mode_for_ai_features(true, None, ctx);
        });
    }

    fn press_enter(&self, app: &mut App) {
        self.input.update(app, |input, ctx| input.input_enter(ctx));
    }

    fn click(&self, app: &mut App, action: FitWarningAction) {
        let card = self.input.read(app, |input, _| input.fit_warning.clone());
        card.update(app, |card, ctx| card.handle_action(&action, ctx));
    }

    fn warning(&self, app: &App) -> Option<FitWarning> {
        self.input
            .read(app, |input, ctx| input.fit_warning.as_ref(ctx).warning())
    }

    fn over(&self, app: &App) -> Option<u32> {
        self.warning(app).map(|warning| warning.excess.over)
    }

    fn text(&self, app: &App) -> String {
        self.input.read(app, |input, ctx| input.buffer_text(ctx))
    }

    fn select_text(&self, app: &mut App, text: &str) {
        let context_model = self.context_model(app);
        context_model.update(app, |model, ctx| {
            model.set_pending_context_selected_text(Some(text.to_string()), false, ctx);
        });
    }

    fn queue(&self, app: &mut App, text: &str) -> QueuedQueryId {
        let query = QueuedQuery::new(text.to_string(), QueuedQueryOrigin::QueueSlashCommand);
        let id = query.id();
        QueuedQueryModel::handle(app).update(app, |model, ctx| {
            model.append(self.conversation_id, query, ctx);
        });
        id
    }

    fn queued(&self, app: &App) -> usize {
        QueuedQueryModel::handle(app).read(app, |model, _| model.queue(self.conversation_id).len())
    }

    /// The conversation's turn to send this row comes.
    fn fire(&self, app: &mut App, text: &str, id: QueuedQueryId) -> bool {
        self.input.update(app, |input, ctx| {
            input.submit_queued_prompt(text.to_string(), self.conversation_id, id, ctx)
        })
    }
}

fn typed() -> AgentViewEntryOrigin {
    AgentViewEntryOrigin::Input {
        was_prompt_autodetected: false,
        was_mode_explicitly_chosen: false,
    }
}

fn turn_on_autodetection(app: &mut App) {
    AISettings::handle(app).update(app, |settings, ctx| {
        let _ = settings
            .ai_autodetection_enabled_internal
            .set_value(true, ctx);
    });
}

fn enable_features() -> impl Sized {
    [
        FeatureFlag::AgentMode,
        FeatureFlag::AgentView,
        FeatureFlag::AgentViewBlockContext,
        FeatureFlag::ContextWindowUsageV2,
        FeatureFlag::QueueSlashCommand,
        FeatureFlag::CreateProjectFlow,
    ]
    .map(|flag| flag.override_enabled(true))
}

fn test<F: FnOnce(&mut App, Fixture) + 'static>(test: F) {
    App::test((), |mut app| async move {
        let _flags = enable_features();
        let fixture = Fixture::new(&mut app);
        test(&mut app, fixture);
    });
}

/// For commands that need a local session.
fn in_local_session<F: FnOnce(&mut App, Fixture) + 'static>(test: F) {
    App::test((), |mut app| async move {
        let _flags = enable_features();
        initialize_app(&mut app);
        let terminal = add_window_with_bootstrapped_terminal(&mut app, None, None).await;
        let fixture = Fixture::in_terminal(&mut app, terminal);
        test(&mut app, fixture);
    });
}

#[test]
fn a_message_that_just_fits_is_sent_and_one_token_more_is_held_back() {
    test(|app, fixture| {
        let needed = CONVERSATION + message_tokens([MESSAGE]);
        fixture.write(app, MESSAGE);
        fixture.set_space(app, Some(needed - 1));
        fixture.press_enter(app);
        assert_eq!(fixture.over(app), Some(1));
        assert_eq!(fixture.text(app), MESSAGE);
        assert_eq!(fixture.sent.get(), 0);

        // Enough space: the warning goes, and the message can be sent.
        fixture.set_space(app, Some(needed));
        assert_eq!(fixture.warning(app), None);
        assert_eq!(fixture.text(app), MESSAGE);
        fixture.press_enter(app);
        assert_eq!(fixture.warning(app), None);
        assert_eq!(fixture.sent.get(), 1);
        assert_eq!(fixture.text(app), "");
    });
}

#[test]
fn there_is_no_warning_while_the_window_is_unknown() {
    test(|app, fixture| {
        fixture.write(app, MESSAGE);
        fixture.set_space(app, None);
        fixture.press_enter(app);
        assert_eq!(fixture.warning(app), None);
        assert_eq!(fixture.sent.get(), 1);
    });
}

#[test]
fn attached_text_counts_and_stays_attached() {
    test(|app, fixture| {
        let selected = "error: something went wrong\n".repeat(50);
        let space = CONVERSATION + message_tokens([MESSAGE]);
        fixture.set_space(app, Some(space));
        fixture.select_text(app, &selected);
        fixture.write(app, MESSAGE);
        fixture.press_enter(app);
        assert_eq!(
            fixture.over(app),
            Some(message_tokens([MESSAGE, &selected]) - message_tokens([MESSAGE]))
        );
        assert_eq!(fixture.sent.get(), 0);
        let context_model = fixture.context_model(app);
        context_model.read(app, |model, _| {
            assert_eq!(model.pending_context_selected_text(), Some(&selected));
        });

        // Without it, the message fits.
        context_model.update(app, |model, ctx| model.reset_context_to_default(ctx));
        assert_eq!(fixture.warning(app), None);
    });
}

#[test]
fn the_warning_follows_the_message_and_the_limits() {
    test(|app, fixture| {
        fixture.set_space(app, Some(CONVERSATION + 20));
        fixture.write(app, &MESSAGE.repeat(10));
        fixture.press_enter(app);
        let over = fixture.over(app).expect("a warning");

        fixture.write(app, &MESSAGE.repeat(5));
        assert!(fixture.over(app).is_some_and(|now| now < over));
        fixture.set_space(app, Some(CONVERSATION));
        assert!(fixture
            .over(app)
            .is_some_and(|now| now == message_tokens([MESSAGE.repeat(5).as_str()])));

        // It's gone once the message fits, and doesn't come back until it's sent.
        fixture.set_space(app, Some(CONVERSATION + 20));
        fixture.write(app, MESSAGE);
        assert_eq!(fixture.warning(app), None);
        fixture.write(app, &MESSAGE.repeat(10));
        assert_eq!(fixture.warning(app), None);
        assert_eq!(fixture.sent.get(), 0);
    });
}

#[test]
fn escape_and_an_empty_input_dismiss_the_warning() {
    test(|app, fixture| {
        fixture.set_space(app, Some(CONVERSATION));
        fixture.write(app, MESSAGE);
        fixture.press_enter(app);
        assert!(fixture.warning(app).is_some());
        fixture
            .input
            .update(app, |input, ctx| input.editor_escape(ctx));
        assert_eq!(fixture.warning(app), None);
        assert_eq!(fixture.text(app), MESSAGE);

        fixture.press_enter(app);
        assert!(fixture.warning(app).is_some());
        fixture.write(app, "");
        assert_eq!(fixture.warning(app), None);
    });
}

#[test]
fn send_anyway_sends_that_message_only() {
    test(|app, fixture| {
        fixture.set_space(app, Some(CONVERSATION));
        fixture.write(app, MESSAGE);
        fixture.press_enter(app);
        fixture.click(app, FitWarningAction::SendAnyway);
        assert_eq!(fixture.sent.get(), 1);
        assert_eq!(fixture.last_sent(app).as_deref(), Some(MESSAGE));
        assert_eq!(fixture.warning(app), None);
        assert_eq!(fixture.text(app), "");

        fixture.write(app, MESSAGE);
        fixture.press_enter(app);
        assert!(fixture.warning(app).is_some());
        assert_eq!(fixture.sent.get(), 1);
    });
}

#[test]
fn a_new_conversation_takes_the_message_unsent() {
    test(|app, fixture| {
        fixture.set_space(app, Some(CONVERSATION));
        fixture.write(app, MESSAGE);
        fixture.select_text(app, "some output");
        fixture.press_enter(app);
        assert!(fixture.warning(app).unwrap().offers_new_conversation());

        fixture.click(app, FitWarningAction::NewConversation);
        let selected = fixture
            .input
            .read(app, |input, ctx| input.selected_conversation_id(ctx));
        assert!(selected.is_some_and(|id| id != fixture.conversation_id));
        assert_eq!(fixture.warning(app), None);
        assert_eq!(fixture.text(app), MESSAGE);
        assert_eq!(fixture.sent.get(), 0);
        fixture.input.read(app, |input, ctx| {
            assert!(input.ai_input_model.as_ref(ctx).is_ai_input_enabled());
            assert_eq!(
                input
                    .ai_context_model
                    .as_ref(ctx)
                    .pending_context_selected_text()
                    .map(String::as_str),
                Some("some output")
            );
        });

        // There, it fits.
        fixture.press_enter(app);
        assert_eq!(fixture.sent.get(), 1);
    });
}

#[test]
fn a_message_too_long_for_any_conversation_is_held_back_from_a_new_one() {
    test(|app, fixture| {
        fixture.set_space(app, Some(5));
        fixture.terminal.update(app, |view, ctx| {
            let origin = AgentViewEntryOrigin::SlashCommand {
                trigger: SlashCommandTrigger::input(),
            };
            view.enter_agent_view_for_new_conversation(Some(MESSAGE.to_string()), origin, ctx);
        });
        let warning = fixture.warning(app).expect("a warning");
        assert_eq!(
            warning.details(),
            format!(
                "It's ~{} tokens over the usable space (estimated).",
                message_tokens([MESSAGE]) - 5
            )
        );
        assert!(!warning.offers_new_conversation());
        assert_eq!(fixture.text(app), MESSAGE);
        assert_eq!(fixture.sent.get(), 0);
    });
}

#[test]
fn commands_that_send_a_prompt_are_checked_and_compacting_is_not() {
    test(|app, fixture| {
        fixture.input.read(app, |input, ctx| {
            let sends = |text: &str| input.outgoing_message(text, ctx).map(|sent| sent.text);
            let plan = "/plan a new parser";
            assert_eq!(sends(plan).as_deref(), Some(plan));
            assert_eq!(sends("/compact"), None);
            assert_eq!(sends("/compact the tests"), None);
            assert_eq!(sends(MESSAGE).as_deref(), Some(MESSAGE));
        });
        fixture.set_space(app, Some(CONVERSATION));
        fixture.write(app, "/plan a new parser");
        fixture.press_enter(app);
        assert!(fixture.warning(app).is_some());
        assert_eq!(fixture.text(app), "/plan a new parser");
        assert_eq!(fixture.sent.get(), 0);
    });
}

#[test]
fn a_queued_message_that_wont_fit_goes_to_an_empty_input() {
    test(|app, fixture| {
        fixture.set_space(app, Some(CONVERSATION));
        let id = fixture.queue(app, MESSAGE);
        assert!(!fixture.fire(app, MESSAGE, id));
        assert_eq!(fixture.warning(app).unwrap().message, HeldMessage::Input);
        assert_eq!(fixture.text(app), MESSAGE);
        assert_eq!(fixture.queued(app), 0);
        assert_eq!(fixture.sent.get(), 0);
    });
}

#[test]
fn a_queued_message_that_wont_fit_waits_while_the_input_has_a_draft() {
    test(|app, fixture| {
        fixture.set_space(app, Some(CONVERSATION));
        let id = fixture.queue(app, MESSAGE);
        fixture.write(app, "a draft");
        assert!(!fixture.fire(app, MESSAGE, id));
        let warning = fixture.warning(app).unwrap();
        assert_eq!(warning.message, HeldMessage::Queued(id));
        assert_eq!(warning.title(), "The queued message won't fit.");
        assert!(!warning.offers_new_conversation());
        assert_eq!(fixture.queued(app), 1);

        // Writing more doesn't change it.
        fixture.write(app, "a longer draft");
        assert_eq!(fixture.warning(app), Some(warning));

        fixture.click(app, FitWarningAction::SendAnyway);
        assert_eq!(fixture.sent.get(), 1);
        assert_eq!(fixture.last_sent(app).as_deref(), Some(MESSAGE));
        assert_eq!(fixture.queued(app), 0);
        assert_eq!(fixture.text(app), "a longer draft");
        assert_eq!(fixture.warning(app), None);
    });
}

#[test]
fn a_queued_message_that_fits_is_sent() {
    test(|app, fixture| {
        fixture.set_space(app, Some(CONVERSATION * 2));
        let id = fixture.queue(app, MESSAGE);
        assert!(fixture.fire(app, MESSAGE, id));
        assert_eq!(fixture.sent.get(), 1);
        assert_eq!(fixture.warning(app), None);
    });
}

#[test]
fn a_prompt_after_the_queue_command_is_held_back_without_the_command() {
    test(|app, fixture| {
        fixture.set_space(app, Some(CONVERSATION));
        fixture.input.update(app, |input, ctx| {
            let argument = MESSAGE.to_string();
            input.execute_slash_command(
                &commands::QUEUE,
                Some(&argument),
                SlashCommandTrigger::input(),
                false,
                ctx,
            );
        });
        assert!(fixture.warning(app).is_some());
        assert_eq!(fixture.text(app), MESSAGE);
        assert_eq!(fixture.sent.get(), 0);
        assert_eq!(fixture.queued(app), 0);
    });
}

#[test]
fn a_run_without_a_user_is_never_held_back() {
    test(|app, fixture| {
        AppExecutionMode::handle(app).update(app, |mode, ctx| {
            *mode = AppExecutionMode::new(ExecutionMode::Sdk, false, ctx);
        });
        fixture.set_space(app, Some(CONVERSATION));
        fixture.write(app, MESSAGE);
        fixture.press_enter(app);
        assert_eq!(fixture.warning(app), None);
        assert_eq!(fixture.sent.get(), 1);
    });
}

#[test]
fn a_held_message_cant_become_a_command_unless_the_user_makes_it_one() {
    test(|app, fixture| {
        turn_on_autodetection(app);
        let agent = InputConfig {
            input_type: InputType::AI,
            is_locked: true,
        };
        let detected = InputConfig {
            is_locked: false,
            ..agent
        };
        let set_mode = |app: &mut App, config: InputConfig| {
            let model = fixture
                .input
                .read(app, |input, _| input.ai_input_model.clone());
            model.update(app, |model, ctx| {
                model.set_input_config(config, false, None, ctx);
            });
        };
        fixture.set_space(app, Some(CONVERSATION));
        fixture.write(app, "ls -la");
        set_mode(app, detected);
        fixture.press_enter(app);
        assert!(fixture.warning(app).is_some());
        assert_eq!(fixture.mode(app), agent);
        fixture.write(app, "ls -la /tmp");
        assert_eq!(fixture.mode(app), agent);

        // The user makes it a command: it isn't a message that won't fit any more.
        set_mode(app, agent.with_input_type(InputType::Shell));
        assert_eq!(fixture.warning(app), None);
        assert_eq!(fixture.mode(app).input_type, InputType::Shell);
        assert_eq!(fixture.text(app), "ls -la /tmp");

        // Sending a held message lets autodetection go on.
        set_mode(app, detected);
        fixture.press_enter(app);
        fixture.click(app, FitWarningAction::SendAnyway);
        assert_eq!(fixture.sent.get(), 1);
        assert!(!fixture.mode(app).is_locked);
    });
}

#[test]
fn a_message_held_back_in_a_new_conversation_stays_a_message() {
    test(|app, fixture| {
        turn_on_autodetection(app);
        fixture.set_space(app, Some(1));
        fixture.terminal.update(app, |view, ctx| {
            let origin = AgentViewEntryOrigin::SlashCommand {
                trigger: SlashCommandTrigger::input(),
            };
            view.enter_agent_view_for_new_conversation(Some("ls -la".to_string()), origin, ctx);
        });
        assert!(fixture.warning(app).is_some());
        let mode = fixture.mode(app);
        assert!(mode.input_type.is_ai() && mode.is_locked);
    });
}

#[test]
fn send_anyway_sends_the_text_and_not_what_an_open_menu_has_selected() {
    test(|app, fixture| {
        fixture.set_space(app, Some(CONVERSATION));
        fixture.write(app, MESSAGE);
        fixture.press_enter(app);
        fixture.write(app, "/p");
        fixture.input.update(app, |input, ctx| {
            input.suggestions_mode_model.update(ctx, |model, ctx| {
                model.set_mode(InputSuggestionsMode::SlashCommands, ctx);
            });
        });
        assert!(fixture.warning(app).is_some());
        fixture.click(app, FitWarningAction::SendAnyway);
        assert_eq!(fixture.sent.get(), 1);
        assert_eq!(fixture.last_sent(app).as_deref(), Some("/p"));
        assert_eq!(fixture.text(app), "");
        fixture.input.read(app, |input, ctx| {
            assert!(!input
                .suggestions_mode_model
                .as_ref(ctx)
                .is_inline_menu_open());
        });
    });
}

#[test]
fn a_new_project_is_checked_by_itself_and_sent_from_the_terminal_at_once() {
    in_local_session(|app, fixture| {
        // From the terminal, with no conversation open.
        fixture.terminal.update(app, |view, ctx| {
            view.agent_view_controller()
                .clone()
                .update(ctx, |controller, ctx| controller.exit_agent_view(ctx));
        });
        let description = "a program that sorts photographs by date";
        let command = format!("/create-new-project {description}");
        fixture.set_space(app, Some(message_tokens([description]) - 1));
        fixture.write(app, &command);
        fixture.press_enter(app);
        let warning = fixture.warning(app).expect("a warning");
        assert_eq!(warning.excess.over, 1);
        assert!(!warning.offers_new_conversation());
        assert_eq!(fixture.text(app), command);
        let mode = fixture.mode(app);
        assert!(mode.input_type.is_ai() && mode.is_locked);
        assert_eq!(fixture.sent.get(), 0);

        // One click is enough.
        fixture.click(app, FitWarningAction::SendAnyway);
        assert_eq!(fixture.sent.get(), 1);
        assert_eq!(fixture.warning(app), None);
        assert_eq!(fixture.text(app), "");
    });
}

#[test]
fn send_anyway_sends_what_a_queued_row_is_being_edited_to() {
    test(|app, fixture| {
        fixture.set_space(app, Some(CONVERSATION));
        let id = fixture.queue(app, MESSAGE);
        fixture.write(app, "a draft");
        fixture.fire(app, MESSAGE, id);
        let panel = fixture
            .input
            .read(app, |input, _| input.queued_prompts_panel().cloned())
            .expect("a queue");
        panel.update(app, |panel, ctx| {
            panel.handle_action(&QueuedPromptsPanelAction::StartEditingRow(id), ctx);
        });
        panel.update(app, |panel, ctx| {
            panel.set_edit_buffer_text_for_test("something else", ctx);
        });
        fixture.click(app, FitWarningAction::SendAnyway);
        assert_eq!(fixture.sent.get(), 1);
        assert_eq!(fixture.last_sent(app).as_deref(), Some("something else"));
        assert_eq!(fixture.queued(app), 0);
    });
}

#[test]
fn a_queued_message_doesnt_join_what_is_attached_to_a_draft() {
    test(|app, fixture| {
        fixture.set_space(app, Some(CONVERSATION));
        let id = fixture.queue(app, MESSAGE);
        let context_model = fixture.context_model(app);
        context_model.update(app, |model, ctx| {
            let file = PendingFile {
                file_name: "notes.txt".to_string(),
                file_path: "/tmp/notes.txt".into(),
                mime_type: "text/plain".to_string(),
            };
            model.append_pending_attachments(vec![PendingAttachment::File(file)], ctx);
        });
        assert!(!fixture.fire(app, MESSAGE, id));
        assert_eq!(
            fixture.warning(app).unwrap().message,
            HeldMessage::Queued(id)
        );
        assert_eq!(fixture.queued(app), 1);
        assert_eq!(fixture.text(app), "");
    });
}

#[test]
fn a_queued_message_held_back_in_the_background_warns_once_its_conversation_is_opened() {
    test(|app, fixture| {
        // An empty conversation is dropped when it's left.
        fixture.write(app, "hello");
        fixture.press_enter(app);
        fixture.finish_reply(app, CONVERSATION);
        fixture.set_space(app, Some(CONVERSATION));
        let id = fixture.queue(app, MESSAGE);
        fixture.open_conversation(app, None);
        assert!(!fixture.fire(app, MESSAGE, id));
        assert_eq!(fixture.warning(app), None);
        assert_eq!(fixture.queued(app), 1);

        fixture.open_conversation(app, Some(fixture.conversation_id));
        assert_eq!(
            fixture.warning(app).expect("a warning").message,
            HeldMessage::Queued(id)
        );
    });
}

#[test]
fn a_prompt_for_a_conversation_that_isnt_open_goes_on_to_it() {
    // The input would send it to the one that's open.
    test(|app, fixture| {
        fixture.set_space(app, Some(1));
        fixture.open_conversation(app, None);
        let is_held_back = fixture.input.update(app, |input, ctx| {
            input.holds_back_prompt(MESSAGE, fixture.conversation_id, ctx)
        });
        assert!(!is_held_back);
        assert_eq!(fixture.warning(app), None);
        assert_eq!(fixture.text(app), "");
    });
}

#[test]
fn a_new_conversation_leaves_out_the_commands_run_in_the_last_one() {
    test(|app, fixture| {
        fixture.run_command(app);
        fixture.set_space(app, Some(message_tokens([MESSAGE])));
        fixture.terminal.update(app, |view, ctx| {
            let origin = AgentViewEntryOrigin::SlashCommand {
                trigger: SlashCommandTrigger::input(),
            };
            view.enter_agent_view_for_new_conversation(Some(MESSAGE.to_string()), origin, ctx);
        });
        assert_eq!(fixture.warning(app), None);
        assert_eq!(fixture.sent.get(), 1);
    });
}

#[test]
fn a_message_moved_to_a_new_conversation_stays_a_message_until_its_sent() {
    test(|app, fixture| {
        turn_on_autodetection(app);
        fixture.set_space(app, Some(CONVERSATION));
        fixture.write(app, "echo hello");
        fixture.press_enter(app);
        fixture.click(app, FitWarningAction::NewConversation);
        assert_eq!(fixture.warning(app), None);
        assert_eq!(fixture.text(app), "echo hello");
        let is_locked_to_agent = |app: &App| {
            let mode = fixture.mode(app);
            mode.input_type.is_ai() && mode.is_locked
        };
        assert!(is_locked_to_agent(app));

        // A command from a prompt chip, or another conversation, doesn't change that.
        fixture.input.update(app, |input, ctx| {
            input.input_contents_before_prompt_chip_command = Some("echo hello".to_string());
            input.latest_block_id = BlockId::new();
            let completed = completed_command("cd /tmp");
            input.handle_block_completed_event(completed.clone(), ctx);
            input.handle_after_block_completed_event(completed.block_type, ctx);
        });
        assert_eq!(fixture.text(app), "echo hello");
        assert!(is_locked_to_agent(app));
        fixture.open_conversation(app, None);
        assert_eq!(fixture.text(app), "echo hello");
        assert!(is_locked_to_agent(app));

        fixture.press_enter(app);
        assert_eq!(fixture.sent.get(), 1);
        assert!(!fixture.mode(app).is_locked);

        // Only that message: other conversations open as they always have.
        fixture.write(app, "a draft");
        fixture.open_conversation(app, None);
        assert!(!fixture.mode(app).is_locked);
    });
}

#[test]
fn a_queued_message_keeps_its_place_while_the_agent_is_replying() {
    test(|app, fixture| {
        fixture.write(app, "hello");
        fixture.press_enter(app);
        fixture.finish_reply(app, CONVERSATION);
        fixture.set_status(app, ConversationStatus::InProgress);
        fixture.set_space(app, Some(CONVERSATION));
        let id = fixture.queue(app, MESSAGE);
        fixture.queue(app, "the next one");

        // Sent early, with the row's button.
        assert!(!fixture.fire(app, MESSAGE, id));
        assert_eq!(
            fixture.warning(app).unwrap().message,
            HeldMessage::Queued(id)
        );
        assert_eq!(fixture.queued(app), 2);
        assert_eq!(fixture.text(app), "");

        // The reply is done, so it's this message's turn, not the next one's.
        fixture.set_status(app, ConversationStatus::Success);
        assert!(!fixture.fire(app, MESSAGE, id));
        assert_eq!(fixture.warning(app).unwrap().message, HeldMessage::Input);
        assert_eq!(fixture.text(app), MESSAGE);
        assert_eq!(fixture.queued(app), 1);
        assert_eq!(fixture.sent.get(), 1);
    });
}

#[test]
fn a_queued_message_doesnt_replace_a_menu_or_take_a_loading_image() {
    test(|app, fixture| {
        fixture.set_space(app, Some(CONVERSATION));
        let id = fixture.queue(app, MESSAGE);
        let set_mode = |app: &mut App, mode: InputSuggestionsMode| {
            fixture.input.update(app, |input, ctx| {
                input
                    .suggestions_mode_model
                    .update(ctx, |model, ctx| model.set_mode(mode, ctx));
            });
        };
        set_mode(app, InputSuggestionsMode::ConversationMenu);
        assert!(!fixture.fire(app, MESSAGE, id));
        assert_eq!(fixture.text(app), "");
        assert_eq!(fixture.queued(app), 1);
        set_mode(app, InputSuggestionsMode::Closed);

        fixture.input.update(app, |input, ctx| {
            input.set_is_processing_attached_images(true, ctx);
        });
        assert!(!fixture.fire(app, MESSAGE, id));
        assert_eq!(fixture.text(app), "");
        assert_eq!(fixture.queued(app), 1);
        assert_eq!(
            fixture.warning(app).unwrap().message,
            HeldMessage::Queued(id)
        );

        fixture.input.update(app, |input, ctx| {
            input.set_is_processing_attached_images(false, ctx);
        });
        assert!(!fixture.fire(app, MESSAGE, id));
        assert_eq!(fixture.text(app), MESSAGE);
        assert_eq!(fixture.queued(app), 0);
    });
}

#[test]
fn the_warning_about_a_queued_message_comes_back_with_its_conversation() {
    test(|app, fixture| {
        fixture.write(app, "hello");
        fixture.press_enter(app);
        fixture.finish_reply(app, CONVERSATION);
        fixture.set_space(app, Some(CONVERSATION));
        let id = fixture.queue(app, MESSAGE);
        assert!(!fixture.fire(app, MESSAGE, id));
        let warning = fixture.warning(app);
        assert!(warning.is_some());
        for _ in 0..2 {
            fixture.open_conversation(app, None);
            assert_eq!(fixture.warning(app), None);
            fixture.open_conversation(app, Some(fixture.conversation_id));
            assert_eq!(fixture.warning(app), warning);
        }

        // Not once the user has dismissed it.
        fixture
            .input
            .update(app, |input, ctx| input.editor_escape(ctx));
        fixture.open_conversation(app, None);
        fixture.open_conversation(app, Some(fixture.conversation_id));
        assert_eq!(fixture.warning(app), None);
        assert_eq!(fixture.queued(app), 1);
    });
}

#[test]
fn text_that_isnt_a_command_any_more_is_checked_and_sent_as_its_written() {
    test(|app, fixture| {
        let text = "/new is what I typed";
        fixture.set_space(app, Some(CONVERSATION));
        fixture.write(app, text);
        // As Escape does in the slash menu.
        fixture.input.update(app, |input, ctx| {
            input
                .slash_command_model
                .update(ctx, |model, ctx| model.disable(ctx));
        });
        fixture.press_enter(app);
        assert_eq!(fixture.over(app), Some(message_tokens([text])));
        fixture.click(app, FitWarningAction::SendAnyway);
        assert_eq!(fixture.sent.get(), 1);
        assert_eq!(fixture.last_sent(app).as_deref(), Some(text));
    });
}

#[test]
fn a_new_project_doesnt_count_what_is_attached() {
    in_local_session(|app, fixture| {
        let description = "a photo organizer";
        fixture.set_space(app, Some(message_tokens([description])));
        fixture.run_command(app);
        fixture.select_text(app, "some output");
        fixture.write(app, &format!("/create-new-project {description}"));
        fixture.press_enter(app);
        assert_eq!(fixture.warning(app), None);
        assert_eq!(fixture.sent.get(), 1);
    });
}

#[test]
fn a_new_conversation_is_offered_if_leaving_out_the_commands_run_helps() {
    test(|app, fixture| {
        fixture.run_command(app);
        fixture.set_space(app, Some(message_tokens([MESSAGE])));
        fixture.write(app, MESSAGE);
        fixture.press_enter(app);
        assert!(fixture.warning(app).unwrap().offers_new_conversation());
        fixture.click(app, FitWarningAction::NewConversation);
        fixture.press_enter(app);
        assert_eq!(fixture.warning(app), None);
        assert_eq!(fixture.sent.get(), 1);
    });
}

#[test]
fn the_warning_follows_what_a_finished_command_leaves_in_the_input() {
    test(|app, fixture| {
        fixture.set_space(app, Some(CONVERSATION));
        fixture.write(app, MESSAGE);
        fixture.press_enter(app);
        let warning = fixture.warning(app);
        assert!(warning.is_some());
        let finish_command = |app: &mut App, draft: Option<&str>| {
            fixture.input.update(app, |input, ctx| {
                input.input_contents_before_prompt_chip_command = draft.map(str::to_string);
                input.latest_block_id = BlockId::new();
                input.handle_block_completed_event(completed_command("cd /tmp"), ctx);
            });
        };

        // One from a prompt chip puts the draft back.
        finish_command(app, Some(MESSAGE));
        assert_eq!(fixture.text(app), MESSAGE);
        assert_eq!(fixture.warning(app), warning);

        finish_command(app, None);
        assert_eq!(fixture.text(app), "");
        assert_eq!(fixture.warning(app), None);
    });
}

#[test]
fn the_warning_about_a_queued_message_comes_back_after_the_one_about_the_input() {
    test(|app, fixture| {
        fixture.set_space(app, Some(CONVERSATION));
        let id = fixture.queue(app, MESSAGE);
        fixture.write(app, "a draft");
        fixture.fire(app, MESSAGE, id);
        let about_the_row = fixture.warning(app);
        assert_eq!(about_the_row.unwrap().message, HeldMessage::Queued(id));

        fixture.press_enter(app);
        assert_eq!(fixture.warning(app).unwrap().message, HeldMessage::Input);
        fixture.write(app, "");
        assert_eq!(fixture.warning(app), about_the_row);

        // Escape takes them one at a time.
        fixture.write(app, "a draft");
        fixture.press_enter(app);
        assert_eq!(fixture.warning(app).unwrap().message, HeldMessage::Input);
        let escape = |app: &mut App| {
            fixture
                .input
                .update(app, |input, ctx| input.editor_escape(ctx));
        };
        escape(app);
        assert_eq!(fixture.warning(app), about_the_row);
        escape(app);
        assert_eq!(fixture.warning(app), None);
        assert_eq!(fixture.queued(app), 1);
    });
}

#[test]
fn text_that_isnt_a_command_any_more_is_checked_from_the_terminal_too() {
    test(|app, fixture| {
        fixture.terminal.update(app, |view, ctx| {
            view.agent_view_controller()
                .clone()
                .update(ctx, |controller, ctx| controller.exit_agent_view(ctx));
        });
        let text = "/new is what I typed";
        fixture.set_space(app, Some(message_tokens([text]) - 1));
        fixture.write(app, text);
        fixture.input.update(app, |input, ctx| {
            // As the toggle beside the input does.
            input.ai_input_model.update(ctx, |model, ctx| {
                let agent = InputConfig {
                    input_type: InputType::AI,
                    is_locked: true,
                };
                let source = InputTypeAutoDetectionSource::ManualToggle;
                model.set_input_config(agent, false, Some(source), ctx);
            });
            input
                .slash_command_model
                .update(ctx, |model, ctx| model.disable(ctx));
        });
        fixture.press_enter(app);
        assert_eq!(fixture.over(app), Some(1));
        assert_eq!(fixture.text(app), text);
        assert_eq!(fixture.sent.get(), 0);
        fixture.click(app, FitWarningAction::SendAnyway);
        assert_eq!(fixture.sent.get(), 1);
    });
}

#[test]
fn a_queued_message_keeps_its_place_while_a_queued_command_runs() {
    test(|app, fixture| {
        fixture.set_space(app, Some(CONVERSATION));
        let id = fixture.queue(app, MESSAGE);
        QueuedQueryModel::handle(app).update(app, |model, _| {
            model.arm_command_in_flight(fixture.conversation_id);
        });
        assert!(!fixture.fire(app, MESSAGE, id));
        assert_eq!(fixture.queued(app), 1);
        assert_eq!(fixture.text(app), "");
        assert!(fixture.warning(app).is_some());
    });
}

#[test]
fn a_new_conversation_is_offered_when_only_the_commands_run_are_too_much() {
    test(|app, fixture| {
        fixture.open_conversation(app, None);
        fixture.run_command(app);
        fixture.set_space(app, Some(message_tokens([MESSAGE])));
        fixture.write(app, MESSAGE);
        fixture.press_enter(app);
        let warning = fixture.warning(app).expect("a warning");
        assert!(!warning.excess.has_conversation);
        assert!(warning.offers_new_conversation());
        fixture.click(app, FitWarningAction::NewConversation);
        assert_eq!(fixture.text(app), MESSAGE);
        fixture.press_enter(app);
        assert_eq!(fixture.warning(app), None);
        assert_eq!(fixture.sent.get(), 1);
    });
}

#[test]
fn a_queued_message_whose_turn_has_passed_is_sent_once_it_fits() {
    test(|app, fixture| {
        fixture.set_space(app, Some(CONVERSATION));
        let id = fixture.queue(app, MESSAGE);
        fixture.queue(app, "the next one");
        fixture.write(app, "a draft");
        assert!(!fixture.fire(app, MESSAGE, id));

        // Not while it's still too long.
        fixture.set_space(app, Some(CONVERSATION + 1));
        assert!(fixture.warning(app).is_some());
        assert_eq!(fixture.sent.get(), 0);

        fixture.set_space(app, Some(CONVERSATION * 2));
        assert_eq!(fixture.warning(app), None);
        assert_eq!(fixture.sent.get(), 1);
        assert_eq!(fixture.last_sent(app).as_deref(), Some(MESSAGE));
        assert_eq!(fixture.text(app), "a draft");
        // The next one waits for the reply.
        assert_eq!(fixture.queued(app), 1);
    });
}

#[test]
fn a_queued_message_that_fits_before_its_turn_waits_for_it() {
    test(|app, fixture| {
        fixture.write(app, "hello");
        fixture.press_enter(app);
        fixture.finish_reply(app, CONVERSATION);
        fixture.set_status(app, ConversationStatus::InProgress);
        fixture.set_space(app, Some(CONVERSATION));
        let id = fixture.queue(app, MESSAGE);
        assert!(!fixture.fire(app, MESSAGE, id));

        fixture.set_space(app, Some(CONVERSATION * 2));
        assert_eq!(fixture.warning(app), None);
        fixture.set_status(app, ConversationStatus::Success);
        fixture.set_space(app, Some(CONVERSATION * 3));
        assert_eq!(fixture.sent.get(), 1);
        assert_eq!(fixture.queued(app), 1);

        // Its turn comes once the queue hears that the reply is done.
        assert!(fixture.fire(app, MESSAGE, id));
        assert_eq!(fixture.last_sent(app).as_deref(), Some(MESSAGE));
    });
}

#[test]
fn a_new_reply_gives_a_queued_message_its_turn_again() {
    test(|app, fixture| {
        fixture.set_space(app, Some(CONVERSATION));
        let id = fixture.queue(app, MESSAGE);
        fixture.write(app, "hello");
        assert!(!fixture.fire(app, MESSAGE, id));
        fixture.press_enter(app);
        fixture.click(app, FitWarningAction::SendAnyway);
        assert_eq!(fixture.sent.get(), 1);

        fixture.set_status(app, ConversationStatus::Success);
        fixture.set_space(app, Some(CONVERSATION * 2));
        assert_eq!(fixture.sent.get(), 1);
        assert_eq!(fixture.queued(app), 1);
    });
}

#[test]
fn a_queued_message_isnt_sent_by_an_edit_and_the_button_sends_it_once() {
    test(|app, fixture| {
        fixture.set_space(app, Some(CONVERSATION + message_tokens(["short"])));
        let id = fixture.queue(app, MESSAGE);
        fixture.write(app, "a draft");
        assert!(!fixture.fire(app, MESSAGE, id));
        let panel = fixture
            .input
            .read(app, |input, _| input.queued_prompts_panel().cloned())
            .expect("a queue");
        let edit = |app: &mut App, text: &str| {
            panel.update(app, |panel, ctx| {
                panel.handle_action(&QueuedPromptsPanelAction::StartEditingRow(id), ctx);
            });
            panel.update(app, |panel, ctx| {
                panel.set_edit_buffer_text_for_test(text, ctx);
            });
        };
        edit(app, "short");
        panel.update(app, |panel, ctx| panel.commit_edit(ctx));
        assert_eq!(fixture.warning(app), None);
        assert_eq!(fixture.sent.get(), 0);
        // Nor later, by something the user didn't do for it.
        fixture.set_space(app, Some(CONVERSATION + 500));
        assert_eq!(fixture.sent.get(), 0);

        edit(app, "tiny");
        fixture.set_space(app, Some(CONVERSATION * 2));
        assert_eq!(fixture.sent.get(), 0);
        panel.update(app, |panel, ctx| {
            panel.handle_action(&QueuedPromptsPanelAction::SendNow(id), ctx);
        });
        assert_eq!(fixture.sent.get(), 1);
        assert_eq!(fixture.last_sent(app).as_deref(), Some("tiny"));
        assert_eq!(fixture.queued(app), 0);
    });
}

#[test]
fn only_the_first_message_in_the_queue_is_sent_once_it_fits() {
    test(|app, fixture| {
        fixture.set_space(app, Some(CONVERSATION));
        let first = fixture.queue(app, MESSAGE);
        let second = fixture.queue(app, "the next one");
        fixture.write(app, "a draft");
        assert!(!fixture.fire(app, MESSAGE, first));
        // Sent early, with its button, it doesn't get the first one's place.
        assert!(!fixture.fire(app, "the next one", second));

        let move_to = |app: &mut App, index: usize| {
            QueuedQueryModel::handle(app).update(app, |model, ctx| {
                model.reorder(fixture.conversation_id, first, index, ctx);
            });
        };
        move_to(app, 1);
        fixture.set_space(app, Some(CONVERSATION * 2));
        assert_eq!(fixture.sent.get(), 0);

        move_to(app, 0);
        assert_eq!(fixture.sent.get(), 0);
        fixture.set_space(app, Some(CONVERSATION * 3));
        assert_eq!(fixture.sent.get(), 1);
        assert_eq!(fixture.last_sent(app).as_deref(), Some(MESSAGE));
        assert_eq!(fixture.queued(app), 1);
    });
}

#[test]
fn a_queued_message_isnt_sent_while_the_space_is_unknown() {
    test(|app, fixture| {
        fixture.set_space(app, Some(CONVERSATION));
        let id = fixture.queue(app, MESSAGE);
        fixture.write(app, "a draft");
        assert!(!fixture.fire(app, MESSAGE, id));
        // As when no model is connected any more.
        fixture.set_space(app, None);
        assert_eq!(fixture.warning(app), None);
        assert_eq!(fixture.sent.get(), 0);
        assert_eq!(fixture.queued(app), 1);

        fixture.set_space(app, Some(CONVERSATION * 2));
        assert_eq!(fixture.sent.get(), 1);
    });
}

#[test]
fn a_queued_message_isnt_sent_during_a_recovery() {
    test(|app, fixture| {
        fixture.write(app, "hello");
        fixture.press_enter(app);
        fixture.finish_reply(app, CONVERSATION);
        fixture.set_status(app, ConversationStatus::TransientError);
        fixture.set_space(app, Some(CONVERSATION));
        let id = fixture.queue(app, MESSAGE);
        fixture.write(app, "a draft");
        assert!(!fixture.fire(app, MESSAGE, id));
        fixture.set_space(app, Some(CONVERSATION * 2));
        assert_eq!(fixture.sent.get(), 1);
        assert_eq!(fixture.queued(app), 1);
    });
}

#[test]
fn a_queued_message_isnt_sent_while_another_conversation_is_busy() {
    test(|app, fixture| {
        fixture.write(app, "hello");
        fixture.press_enter(app);
        fixture.finish_reply(app, CONVERSATION);
        fixture.set_status(app, ConversationStatus::Success);

        fixture.open_conversation(app, None);
        let other = fixture.input.read(app, |input, ctx| {
            input.selected_conversation_id(ctx).expect("a conversation")
        });
        fixture.write(app, "hello from the other one");
        fixture.press_enter(app);
        assert_eq!(fixture.sent.get(), 2);
        let set_status = |app: &mut App, status: ConversationStatus| {
            let terminal_view_id = fixture.terminal.id();
            BlocklistAIHistoryModel::handle(app).update(app, |history, ctx| {
                history.update_conversation_status(terminal_view_id, other, status, ctx);
            });
        };
        let set_command_in_flight = |app: &mut App, in_flight: bool| {
            QueuedQueryModel::handle(app).update(app, |model, _| {
                if in_flight {
                    model.arm_command_in_flight(other);
                } else {
                    model.clear_command_in_flight(other);
                }
            });
        };

        fixture.open_conversation(app, Some(fixture.conversation_id));
        fixture.set_space(app, Some(CONVERSATION));
        let id = fixture.queue(app, MESSAGE);
        fixture.write(app, "a draft");
        assert!(!fixture.fire(app, MESSAGE, id));

        set_status(app, ConversationStatus::InProgress);
        fixture.set_space(app, Some(CONVERSATION * 2));
        assert_eq!(fixture.sent.get(), 2);

        set_status(app, ConversationStatus::Success);
        set_command_in_flight(app, true);
        fixture.set_space(app, Some(CONVERSATION * 3));
        assert_eq!(fixture.sent.get(), 2);

        set_command_in_flight(app, false);
        fixture.set_space(app, Some(CONVERSATION * 4));
        assert_eq!(fixture.sent.get(), 3);
        assert_eq!(fixture.last_sent(app).as_deref(), Some(MESSAGE));
    });
}

#[test]
fn a_queued_message_isnt_sent_to_the_agent_for_a_running_command() {
    test(|app, fixture| {
        fixture.set_space(app, Some(CONVERSATION));
        let id = fixture.queue(app, MESSAGE);
        fixture.write(app, "a draft");
        assert!(!fixture.fire(app, MESSAGE, id));
        fixture.terminal.update(app, |view, _| {
            let mut model = view.model.lock();
            model.simulate_long_running_block("npm run dev", "listening");
        });
        fixture.set_space(app, Some(CONVERSATION * 2));
        assert_eq!(fixture.sent.get(), 0);
        assert_eq!(fixture.queued(app), 1);
    });
}

#[test]
fn a_queued_message_isnt_sent_after_its_warning_is_dismissed() {
    test(|app, fixture| {
        fixture.set_space(app, Some(CONVERSATION));
        let id = fixture.queue(app, MESSAGE);
        fixture.write(app, "a draft");
        assert!(!fixture.fire(app, MESSAGE, id));
        fixture
            .input
            .update(app, |input, ctx| input.editor_escape(ctx));
        fixture.set_space(app, Some(CONVERSATION * 2));
        assert_eq!(fixture.sent.get(), 0);
        assert_eq!(fixture.queued(app), 1);
    });
}

#[test]
fn a_queued_message_held_back_in_the_background_is_sent_if_it_fits_once_opened() {
    test(|app, fixture| {
        fixture.write(app, "hello");
        fixture.press_enter(app);
        fixture.finish_reply(app, CONVERSATION);
        fixture.set_status(app, ConversationStatus::Success);
        fixture.set_space(app, Some(CONVERSATION));
        let id = fixture.queue(app, MESSAGE);
        fixture.open_conversation(app, None);
        assert!(!fixture.fire(app, MESSAGE, id));
        fixture.set_space(app, Some(CONVERSATION * 2));
        assert_eq!(fixture.sent.get(), 1);

        fixture.open_conversation(app, Some(fixture.conversation_id));
        assert_eq!(fixture.sent.get(), 2);
        assert_eq!(fixture.last_sent(app).as_deref(), Some(MESSAGE));
        assert_eq!(fixture.queued(app), 0);
        assert_eq!(fixture.warning(app), None);
    });
}

#[test]
fn a_queued_message_edited_and_still_too_long_is_sent_once_it_fits() {
    test(|app, fixture| {
        fixture.set_space(app, Some(CONVERSATION));
        let id = fixture.queue(app, MESSAGE);
        fixture.write(app, "a draft");
        assert!(!fixture.fire(app, MESSAGE, id));
        QueuedQueryModel::handle(app).update(app, |model, ctx| {
            model.enter_edit_mode(fixture.conversation_id, id, ctx);
        });
        QueuedQueryModel::handle(app).update(app, |model, ctx| {
            model.commit_edit(fixture.conversation_id, "still too long".into(), ctx);
        });
        assert!(fixture.warning(app).is_some());
        fixture.set_space(app, Some(CONVERSATION * 2));
        assert_eq!(fixture.last_sent(app).as_deref(), Some("still too long"));
        assert_eq!(fixture.sent.get(), 1);
    });
}

#[test]
fn a_queued_message_doesnt_take_the_text_attached_to_a_draft() {
    test(|app, fixture| {
        fixture.set_space(app, Some(CONVERSATION));
        let id = fixture.queue(app, MESSAGE);
        fixture.write(app, "a draft");
        assert!(!fixture.fire(app, MESSAGE, id));
        fixture.select_text(app, "error: something went wrong");
        fixture.set_space(app, Some(CONVERSATION * 2));
        assert_eq!(fixture.sent.get(), 0);
        assert_eq!(fixture.queued(app), 1);

        let context_model = fixture.context_model(app);
        context_model.update(app, |model, ctx| model.reset_context_to_default(ctx));
        fixture.set_space(app, Some(CONVERSATION * 3));
        assert_eq!(fixture.sent.get(), 1);
    });
}

#[test]
fn dismissing_the_warning_about_a_later_message_leaves_the_first_ones_turn() {
    test(|app, fixture| {
        fixture.set_space(app, Some(CONVERSATION));
        let first = fixture.queue(app, MESSAGE);
        let second = fixture.queue(app, "the next one");
        fixture.write(app, "a draft");
        assert!(!fixture.fire(app, MESSAGE, first));
        assert!(!fixture.fire(app, "the next one", second));
        assert_eq!(
            fixture.warning(app).unwrap().message,
            HeldMessage::Queued(second)
        );
        fixture
            .input
            .update(app, |input, ctx| input.editor_escape(ctx));
        fixture.set_space(app, Some(CONVERSATION * 2));
        assert_eq!(fixture.sent.get(), 1);
        assert_eq!(fixture.last_sent(app).as_deref(), Some(MESSAGE));
        assert_eq!(fixture.queued(app), 1);
    });
}

#[test]
fn a_subagent_that_was_stopped_doesnt_keep_a_queued_message_in_the_queue() {
    test(|app, fixture| {
        fixture.write(app, "hello");
        fixture.press_enter(app);
        fixture.finish_reply(app, CONVERSATION);
        // Its command was stopped, so it never reports back.
        let terminal_view_id = fixture.terminal.id();
        BlocklistAIHistoryModel::handle(app).update(app, |history, ctx| {
            history
                .create_cli_subagent_task_for_conversation(
                    BlockId::new(),
                    fixture.conversation_id,
                    terminal_view_id,
                    ctx,
                )
                .expect("a subagent");
            let conversation = history.conversation(&fixture.conversation_id).unwrap();
            assert!(conversation.has_active_subagent());
        });
        fixture.set_status(app, ConversationStatus::Success);
        fixture.set_space(app, Some(CONVERSATION));
        let id = fixture.queue(app, MESSAGE);
        fixture.write(app, "a draft");
        assert!(!fixture.fire(app, MESSAGE, id));
        // It may still be running, so nothing is sent unasked.
        fixture.set_space(app, Some(CONVERSATION * 2));
        assert_eq!(fixture.sent.get(), 1);

        fixture.set_space(app, Some(CONVERSATION));
        fixture.write(app, "");
        assert!(!fixture.fire(app, MESSAGE, id));
        assert_eq!(fixture.text(app), MESSAGE);
        assert_eq!(fixture.queued(app), 0);
        assert_eq!(fixture.warning(app).unwrap().message, HeldMessage::Input);
    });
}
