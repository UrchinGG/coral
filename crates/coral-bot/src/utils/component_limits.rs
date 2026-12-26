use serde_json::Value;
use serenity::all::*;

const COLLAPSIBLE: u8 = 24;

/// Checks a view against Discord's limits, and that the bot can read the message back. If it can't,
/// clicks on the message's buttons never reach the bot.
pub fn assert_sendable(view: &[CreateComponent<'_>]) {
    let json = serde_json::to_value(view).unwrap();
    let total: usize = json.as_array().unwrap().iter().map(count).sum();
    assert!(total <= 40, "{total} components");
    let read: Vec<Component> = serde_json::from_str(&json.to_string()).unwrap();
    assert!(!read.iter().any(|c| matches!(c, Component::Unknown(_))));
}

fn count(component: &Value) -> usize {
    let mut total = 1 + component.get("accessory").map_or(0, count);
    if component["type"] == COLLAPSIBLE {
        let items = component["items"].as_array().unwrap();
        assert!((1..=10).contains(&items.len()));
        for item in items {
            assert_text(&item["label"]);
            if let Some(description) = item.get("description") {
                assert_text(description);
            }
            assert!(!children(item).is_empty());
            total += children(item).iter().map(count).sum::<usize>();
        }
    }
    total + children(component).iter().map(count).sum::<usize>()
}

fn children(value: &Value) -> &[Value] {
    value["components"].as_array().map_or(&[], Vec::as_slice)
}

fn assert_text(text: &Value) {
    let length = text.as_str().unwrap().chars().count();
    assert!((1..=100).contains(&length), "{text}");
}
