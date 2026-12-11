//! Binary entry point. The composition root lives in
//! `tg_ai_bot_teloxide::app::run`; this crate only forwards to it.

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tg_ai_bot_teloxide::app::run().await
}

#[cfg(test)]
mod tests {
    use teloxide::types::{Update, UpdateKind};

    #[test]
    fn synthetic_update_shapes_cover_hidden_links_edits_bots_and_anonymous_senders() {
        let hidden_link: Update = serde_json::from_value(serde_json::json!({
            "update_id": 1002,
            "message": {
                "message_id": 1002,
                "date": 1700000000,
                "chat": {"id": -1001000000001_i64, "type": "supergroup"},
                "from": {"id": 900000002, "is_bot": false, "first_name": "Synthetic user"},
                "text": "read this",
                "entities": [{"type": "text_link", "offset": 0, "length": 4, "url": "https://example.org/landing"}]
            }
        }))
        .unwrap();
        let anonymous: Update = serde_json::from_value(serde_json::json!({
            "update_id": 1003,
            "message": {
                "message_id": 1003,
                "date": 1700000000,
                "chat": {"id": -1001000000001_i64, "type": "supergroup"},
                "sender_chat": {"id": -1001000000002_i64, "type": "channel", "title": "Synthetic sender"},
                "text": "anonymous synthetic post"
            }
        }))
        .unwrap();
        let bot_sender: Update = serde_json::from_value(serde_json::json!({
            "update_id": 1004,
            "message": {
                "message_id": 1004,
                "date": 1700000000,
                "chat": {"id": -1001000000001_i64, "type": "supergroup"},
                "from": {"id": 900000003, "is_bot": true, "first_name": "Synthetic helper"},
                "text": "synthetic bot message"
            }
        }))
        .unwrap();
        let edited: Update = serde_json::from_value(serde_json::json!({
            "update_id": 1005,
            "edited_message": {
                "message_id": 1005,
                "date": 1700000000,
                "edit_date": 1700000001,
                "chat": {"id": -1001000000001_i64, "type": "supergroup"},
                "from": {"id": 900000002, "is_bot": false, "first_name": "Synthetic user"},
                "text": "edited synthetic message"
            }
        }))
        .unwrap();

        let UpdateKind::Message(message) = hidden_link.kind else {
            panic!("hidden-link fixture must use the message update variant");
        };
        let entities = message
            .entities()
            .expect("text link fixture must retain text entities");
        assert_eq!(entities.len(), 1);
        assert!(matches!(
            &entities[0].kind,
            teloxide::types::MessageEntityKind::TextLink { url }
                if url.as_str() == "https://example.org/landing"
        ));

        let UpdateKind::Message(message) = anonymous.kind else {
            panic!("anonymous fixture must use the message update variant");
        };
        assert!(message.from.is_none());
        assert!(message.sender_chat.is_some());

        let UpdateKind::Message(message) = bot_sender.kind else {
            panic!("bot fixture must use the message update variant");
        };
        assert!(message.from.is_some_and(|sender| sender.is_bot));

        assert!(matches!(edited.kind, UpdateKind::EditedMessage(_)));
    }
}
