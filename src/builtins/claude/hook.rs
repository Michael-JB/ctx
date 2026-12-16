//! Maps Claude Code hook events onto status words.

use serde_json::Value;

fn state(payload: &serde_json::Map<String, Value>) -> Option<&'static str> {
    match payload.get("hook_event_name").and_then(Value::as_str) {
        Some("UserPromptSubmit" | "PreToolUse") => Some("working"),
        Some("Notification") => Some("blocked"),
        Some("Stop") if awaits_background_work(payload) => Some("monitoring"),
        Some("Stop") => Some("idle"),
        _ => None,
    }
}

/// Whether the turn ended with work Claude resumes on its own: a background
/// task still in flight (a shell command, a monitor, a subagent) or a
/// scheduled wakeup. Claude Code lists only running and pending tasks, so any
/// entry means Claude is waiting on them, not on the user.
fn awaits_background_work(payload: &serde_json::Map<String, Value>) -> bool {
    let pending = |key: &str| {
        payload
            .get(key)
            .and_then(Value::as_array)
            .is_some_and(|entries| !entries.is_empty())
    };
    pending("background_tasks") || pending("session_crons")
}

/// What a hook event means for the context's status.
#[derive(Debug, PartialEq, Eq)]
pub enum Update {
    Set(&'static str),
    Clear,
}

/// The update for one hook event (the JSON Claude Code pipes to hooks).
///
/// Malformed JSON and unknown events yield None: a status hook must never
/// break Claude Code.
pub fn update(raw: &str) -> Option<Update> {
    let Ok(Value::Object(payload)) = serde_json::from_str::<Value>(raw) else {
        return None;
    };
    if payload.get("hook_event_name").and_then(Value::as_str) == Some("SessionEnd") {
        return Some(Update::Clear);
    }
    state(&payload).map(Update::Set)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(name: &str) -> String {
        format!("{{\"hook_event_name\": \"{name}\"}}")
    }

    fn tool_event(name: &str, tool: &str) -> String {
        format!("{{\"hook_event_name\": \"{name}\", \"tool_name\": \"{tool}\"}}")
    }

    fn stop_event(background_tasks: &str, session_crons: &str) -> String {
        format!(
            "{{\"hook_event_name\": \"Stop\", \"background_tasks\": {background_tasks}, \
             \"session_crons\": {session_crons}}}"
        )
    }

    #[test]
    fn events_map_to_states() {
        for (payload, state) in [
            (event("UserPromptSubmit"), "working"),
            (tool_event("PreToolUse", "Bash"), "working"),
            (tool_event("PreToolUse", "Monitor"), "working"),
            (event("Notification"), "blocked"),
            (event("Stop"), "idle"),
            (stop_event("[]", "[]"), "idle"),
        ] {
            assert_eq!(update(&payload), Some(Update::Set(state)));
        }
    }

    #[test]
    fn stopping_with_background_work_pending_is_monitoring() {
        for (payload, state) in [
            (
                stop_event(
                    r#"[{"id": "b1", "type": "shell", "status": "running"}]"#,
                    "[]",
                ),
                "monitoring",
            ),
            (
                stop_event(
                    r#"[{"id": "a1", "type": "subagent", "status": "running"}]"#,
                    "[]",
                ),
                "monitoring",
            ),
            (
                stop_event(
                    r#"[{"id": "a2", "type": "subagent", "status": "pending"}]"#,
                    "[]",
                ),
                "monitoring",
            ),
            (
                stop_event(
                    "[]",
                    r#"[{"id": "c1", "schedule": "57 18 * * *", "recurring": false}]"#,
                ),
                "monitoring",
            ),
        ] {
            assert_eq!(
                update(&payload),
                Some(Update::Set(state)),
                "payload: {payload}"
            );
        }
    }

    #[test]
    fn session_end_clears_the_status() {
        assert_eq!(update(&event("SessionEnd")), Some(Update::Clear));
    }

    #[test]
    fn unusable_input_is_ignored() {
        assert_eq!(update("not json"), None);
        assert_eq!(update("[1, 2]"), None);
        assert_eq!(update(&event("SomethingNew")), None);
    }
}
