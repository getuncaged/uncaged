use uncaged_agent_api as api;

use super::conversation_directories;
use crate::ai::agent::task::Task;

fn context_in(pwd: &str) -> Option<api::InputContext> {
    Some(api::InputContext {
        directory: Some(api::input_context::Directory {
            pwd: pwd.to_string(),
            ..Default::default()
        }),
        ..Default::default()
    })
}

fn message(message: api::message::Message) -> api::Message {
    api::Message {
        message: Some(message),
        ..Default::default()
    }
}

fn query_in(pwd: &str) -> api::Message {
    message(api::message::Message::UserQuery(api::message::UserQuery {
        context: context_in(pwd),
        ..Default::default()
    }))
}

fn result_in(pwd: &str) -> api::Message {
    message(api::message::Message::ToolCallResult(
        api::message::ToolCallResult {
            context: context_in(pwd),
            ..Default::default()
        },
    ))
}

fn skill_run_in(pwd: &str) -> api::Message {
    message(api::message::Message::InvokeSkill(
        api::message::InvokeSkill {
            user_query: Some(api::message::UserQuery {
                context: context_in(pwd),
                ..Default::default()
            }),
            ..Default::default()
        },
    ))
}

fn task(id: &str, messages: Vec<api::Message>) -> api::Task {
    api::Task {
        id: id.to_string(),
        messages,
        ..Default::default()
    }
}

#[test]
fn a_skill_sets_the_initial_directory_even_if_a_later_query_moves() {
    let mut root = task("root", vec![skill_run_in("/first")]);
    assert_eq!(
        Task::api_task_initial_working_directory(&root).as_deref(),
        Some("/first")
    );
    root.messages.push(query_in("/second"));
    assert_eq!(
        Task::api_task_initial_working_directory(&root).as_deref(),
        Some("/first")
    );
}

#[test]
fn a_new_conversation_has_been_in_no_directory() {
    assert!(conversation_directories(&[]).is_empty());
}

#[test]
fn every_directory_the_conversation_has_been_in_counts() {
    // It started in a, the agent went to b and back, and the user asked
    // something in a subtask from c: b's servers are still offered back in a.
    let tasks = [
        task(
            "root",
            vec![
                query_in("/work/a"),
                result_in("/work/b"),
                result_in("/work/a"),
                result_in(""),
            ],
        ),
        task("sub", vec![query_in("/work/c"), skill_run_in("/work/d")]),
    ];
    assert_eq!(
        conversation_directories(&tasks)
            .into_iter()
            .collect::<Vec<_>>(),
        ["/work/a", "/work/b", "/work/c", "/work/d"]
    );
}

#[test]
fn a_hand_offs_directory_doesnt_count() {
    // Warp's server saves a hand-off's context, which the engine never uses:
    // its directory's servers would be tools the model was never told about.
    let hand_off = message(api::message::Message::SystemQuery(
        api::message::SystemQuery {
            r#type: Some(api::message::system_query::Type::HandoffRehydration(
                Default::default(),
            )),
            context: context_in("/elsewhere"),
        },
    ));
    let clone = message(api::message::Message::SystemQuery(
        api::message::SystemQuery {
            r#type: Some(api::message::system_query::Type::CloneRepository(
                Default::default(),
            )),
            context: context_in("/work/clone"),
        },
    ));
    let tasks = [task("root", vec![hand_off, clone])];
    assert_eq!(
        conversation_directories(&tasks)
            .into_iter()
            .collect::<Vec<_>>(),
        ["/work/clone"]
    );
}
