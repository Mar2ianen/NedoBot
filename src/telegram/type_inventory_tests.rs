//! Compile-time inventory for the Bot API types pinned in Cargo.lock.
//! A new teloxide variant makes one of these exhaustive matches fail to compile.

use teloxide::types::{MediaKind, Message, MessageKind, UpdateKind};

pub(crate) const RICH_BLOCK_KIND_NAMES: &[&str] = &[
    "paragraph",
    "heading",
    "pre",
    "footer",
    "divider",
    "mathematical_expression",
    "anchor",
    "list",
    "blockquote",
    "expandable_blockquote",
    "pullquote",
    "collage",
    "slideshow",
    "table",
    "buttons",
    "document",
    "details",
    "map",
    "animation",
    "audio",
    "photo",
    "video",
    "voice_note",
    "thinking",
];

macro_rules! exhaustive_inventory {
    ($function:ident, $disposition_fn:ident, $names:ident, $dispositions:ident, $type:ty, { $($pattern:pat => $name:literal => $disposition:literal),+ $(,)? }) => {
        pub(crate) fn $function(value: &$type) -> &'static str {
            match value { $($pattern => $name,)+ }
        }
        pub(crate) fn $disposition_fn(value: &$type) -> &'static str {
            match value { $($pattern => $disposition,)+ }
        }
        const $names: &[&str] = &[$($name),+];
        const $dispositions: &[(&str, &str)] = &[$(($name, $disposition)),+];
    };
}

exhaustive_inventory!(message_kind_name, message_kind_disposition, MESSAGE_KIND_NAMES, MESSAGE_KIND_DISPOSITIONS, MessageKind, {
    MessageKind::Giveaway(_) => "Giveaway" => "private_raw_only",
    MessageKind::GiveawayCompleted(_) => "GiveawayCompleted" => "private_raw_only",
    MessageKind::GiveawayCreated(_) => "GiveawayCreated" => "private_raw_only",
    MessageKind::GiveawayWinners(_) => "GiveawayWinners" => "private_raw_only",
    MessageKind::NewChatMembers(_) => "NewChatMembers" => "private_raw_only",
    MessageKind::LeftChatMember(_) => "LeftChatMember" => "private_raw_only",
    MessageKind::NewChatTitle(_) => "NewChatTitle" => "private_raw_only",
    MessageKind::NewChatPhoto(_) => "NewChatPhoto" => "private_raw_only",
    MessageKind::DeleteChatPhoto(_) => "DeleteChatPhoto" => "private_raw_only",
    MessageKind::GroupChatCreated(_) => "GroupChatCreated" => "private_raw_only",
    MessageKind::SupergroupChatCreated(_) => "SupergroupChatCreated" => "private_raw_only",
    MessageKind::ChannelChatCreated(_) => "ChannelChatCreated" => "private_raw_only",
    MessageKind::MessageAutoDeleteTimerChanged(_) => "MessageAutoDeleteTimerChanged" => "private_raw_only",
    MessageKind::Pinned(_) => "Pinned" => "private_raw_only",
    MessageKind::ChatShared(_) => "ChatShared" => "private_raw_only",
    MessageKind::UsersShared(_) => "UsersShared" => "private_raw_only",
    MessageKind::Invoice(_) => "Invoice" => "private_raw_only",
    MessageKind::SuccessfulPayment(_) => "SuccessfulPayment" => "private_raw_only",
    MessageKind::RefundedPayment(_) => "RefundedPayment" => "private_raw_only",
    MessageKind::ConnectedWebsite(_) => "ConnectedWebsite" => "private_raw_only",
    MessageKind::WriteAccessAllowed(_) => "WriteAccessAllowed" => "private_raw_only",
    MessageKind::PassportData(_) => "PassportData" => "private_raw_only",
    MessageKind::Dice(_) => "Dice" => "private_raw_only",
    MessageKind::ProximityAlertTriggered(_) => "ProximityAlertTriggered" => "private_raw_only",
    MessageKind::ChatBoostAdded(_) => "ChatBoostAdded" => "private_raw_only",
    MessageKind::ChatBackground(_) => "ChatBackground" => "private_raw_only",
    MessageKind::ChecklistTasksDone(_) => "ChecklistTasksDone" => "private_raw_only",
    MessageKind::ChecklistTasksAdded(_) => "ChecklistTasksAdded" => "private_raw_only",
    MessageKind::CommunityChatAdded(_) => "CommunityChatAdded" => "private_raw_only",
    MessageKind::CommunityChatJoined(_) => "CommunityChatJoined" => "private_raw_only",
    MessageKind::TonWalletTransfer(_) => "TonWalletTransfer" => "private_raw_only",
    MessageKind::PaidMessagesWaived(_) => "PaidMessagesWaived" => "private_raw_only",
    MessageKind::CommunityChatRemoved(_) => "CommunityChatRemoved" => "private_raw_only",
    MessageKind::DirectMessagePriceChanged(_) => "DirectMessagePriceChanged" => "private_raw_only",
    MessageKind::ForumTopicCreated(_) => "ForumTopicCreated" => "private_raw_only",
    MessageKind::ForumTopicEdited(_) => "ForumTopicEdited" => "private_raw_only",
    MessageKind::ForumTopicClosed(_) => "ForumTopicClosed" => "private_raw_only",
    MessageKind::ForumTopicReopened(_) => "ForumTopicReopened" => "private_raw_only",
    MessageKind::GeneralForumTopicHidden(_) => "GeneralForumTopicHidden" => "private_raw_only",
    MessageKind::GeneralForumTopicUnhidden(_) => "GeneralForumTopicUnhidden" => "private_raw_only",
    MessageKind::PaidMessagePriceChanged(_) => "PaidMessagePriceChanged" => "private_raw_only",
    MessageKind::SuggestedPostApproved(_) => "SuggestedPostApproved" => "private_raw_only",
    MessageKind::SuggestedPostApprovalFailed(_) => "SuggestedPostApprovalFailed" => "private_raw_only",
    MessageKind::SuggestedPostDeclined(_) => "SuggestedPostDeclined" => "private_raw_only",
    MessageKind::SuggestedPostPaid(_) => "SuggestedPostPaid" => "private_raw_only",
    MessageKind::SuggestedPostRefunded(_) => "SuggestedPostRefunded" => "private_raw_only",
    MessageKind::GiftInfo(_) => "GiftInfo" => "private_raw_only",
    MessageKind::UniqueGiftInfo(_) => "UniqueGiftInfo" => "private_raw_only",
    MessageKind::ChatOwnerLeft(_) => "ChatOwnerLeft" => "private_raw_only",
    MessageKind::ChatOwnerChanged(_) => "ChatOwnerChanged" => "private_raw_only",
    MessageKind::ManagedBotCreated(_) => "ManagedBotCreated" => "private_raw_only",
    MessageKind::PollOptionAdded(_) => "PollOptionAdded" => "private_raw_only",
    MessageKind::PollOptionDeleted(_) => "PollOptionDeleted" => "private_raw_only",
    MessageKind::VideoChatScheduled(_) => "VideoChatScheduled" => "private_raw_only",
    MessageKind::VideoChatStarted(_) => "VideoChatStarted" => "private_raw_only",
    MessageKind::VideoChatEnded(_) => "VideoChatEnded" => "private_raw_only",
    MessageKind::VideoChatParticipantsInvited(_) => "VideoChatParticipantsInvited" => "private_raw_only",
    MessageKind::WebAppData(_) => "WebAppData" => "private_raw_only",
    MessageKind::Common(_) => "Common" => "public_projected",
    MessageKind::Empty {} => "Empty" => "placeholder",
    MessageKind::Unknown(_) => "Unknown" => "private_raw_only"
});

exhaustive_inventory!(media_kind_name, media_kind_disposition, MEDIA_KIND_NAMES, MEDIA_KIND_DISPOSITIONS, MediaKind, {
    MediaKind::Animation(_) => "Animation" => "bounded_media_resource",
    MediaKind::Audio(_) => "Audio" => "bounded_media_resource",
    MediaKind::Contact(_) => "Contact" => "private_raw_only",
    MediaKind::Document(_) => "Document" => "bounded_media_resource",
    MediaKind::PaidMedia(_) => "PaidMedia" => "private_raw_only",
    MediaKind::Game(_) => "Game" => "private_raw_only",
    MediaKind::Venue(_) => "Venue" => "private_raw_only",
    MediaKind::Location(_) => "Location" => "private_raw_only",
    MediaKind::Photo(_) => "Photo" => "bounded_media_resource",
    MediaKind::LivePhoto(_) => "LivePhoto" => "composite_media_resources",
    MediaKind::RichMessage(_) => "RichMessage" => "safe_paged_block_projection",
    MediaKind::Widget(_) => "Widget" => "private_raw_only",
    MediaKind::Poll(_) => "Poll" => "safe_aggregate_projection",
    MediaKind::Checklist(_) => "Checklist" => "private_raw_only",
    MediaKind::Sticker(_) => "Sticker" => "bounded_media_resource",
    MediaKind::Story(_) => "Story" => "private_raw_only",
    MediaKind::Text(_) => "Text" => "text_searchable",
    MediaKind::Video(_) => "Video" => "bounded_media_resource",
    MediaKind::VideoNote(_) => "VideoNote" => "bounded_media_resource",
    MediaKind::Voice(_) => "Voice" => "bounded_media_resource",
    MediaKind::Migration(_) => "Migration" => "private_raw_only"
});

exhaustive_inventory!(update_kind_name, update_kind_disposition, UPDATE_KIND_NAMES, UPDATE_KIND_DISPOSITIONS, UpdateKind, {
    UpdateKind::Message(_) => "Message" => "routed_ingest",
    UpdateKind::EditedMessage(_) => "EditedMessage" => "routed_edit",
    UpdateKind::ChannelPost(_) => "ChannelPost" => "no_general_public_ingest",
    UpdateKind::EditedChannelPost(_) => "EditedChannelPost" => "no_general_public_ingest",
    UpdateKind::GuestMessage(_) => "GuestMessage" => "no_general_public_ingest",
    UpdateKind::BusinessConnection(_) => "BusinessConnection" => "no_general_public_ingest",
    UpdateKind::BusinessMessage(_) => "BusinessMessage" => "no_general_public_ingest",
    UpdateKind::EditedBusinessMessage(_) => "EditedBusinessMessage" => "no_general_public_ingest",
    UpdateKind::DeletedBusinessMessages(_) => "DeletedBusinessMessages" => "no_general_public_ingest",
    UpdateKind::ManagedBot(_) => "ManagedBot" => "no_general_public_ingest",
    UpdateKind::Subscription(_) => "Subscription" => "no_general_public_ingest",
    UpdateKind::MessageReaction(_) => "MessageReaction" => "routed_reaction_projection",
    UpdateKind::MessageReactionCount(_) => "MessageReactionCount" => "routed_reaction_projection",
    UpdateKind::InlineQuery(_) => "InlineQuery" => "no_general_public_ingest",
    UpdateKind::ChosenInlineResult(_) => "ChosenInlineResult" => "no_general_public_ingest",
    UpdateKind::CallbackQuery(_) => "CallbackQuery" => "conditional_feature_route",
    UpdateKind::ShippingQuery(_) => "ShippingQuery" => "no_general_public_ingest",
    UpdateKind::PreCheckoutQuery(_) => "PreCheckoutQuery" => "no_general_public_ingest",
    UpdateKind::PurchasedPaidMedia(_) => "PurchasedPaidMedia" => "no_general_public_ingest",
    UpdateKind::Poll(_) => "Poll" => "no_general_public_ingest",
    UpdateKind::PollAnswer(_) => "PollAnswer" => "no_general_public_ingest",
    UpdateKind::MyChatMember(_) => "MyChatMember" => "routed_membership",
    UpdateKind::ChatMember(_) => "ChatMember" => "routed_membership",
    UpdateKind::ChatJoinRequest(_) => "ChatJoinRequest" => "no_general_public_ingest",
    UpdateKind::ChatBoost(_) => "ChatBoost" => "no_general_public_ingest",
    UpdateKind::RemovedChatBoost(_) => "RemovedChatBoost" => "no_general_public_ingest",
    UpdateKind::StoppedMessageGeneration(_) => "StoppedMessageGeneration" => "no_general_public_ingest",
    UpdateKind::WidgetQuery(_) => "WidgetQuery" => "no_general_public_ingest",
    UpdateKind::SharedWidgetQuery(_) => "SharedWidgetQuery" => "no_general_public_ingest",
    UpdateKind::Error(_) => "Error" => "no_general_public_ingest"
});

#[test]
fn pinned_telegram_schema_inventory_is_exhaustive_and_used() {
    assert_eq!(MESSAGE_KIND_NAMES.len(), 61);
    assert_eq!(MEDIA_KIND_NAMES.len(), 21);
    assert_eq!(UPDATE_KIND_NAMES.len(), 30);
    assert_eq!(
        MESSAGE_KIND_NAMES
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        61
    );
    assert_eq!(
        MEDIA_KIND_NAMES
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        21
    );
    assert_eq!(
        UPDATE_KIND_NAMES
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        30
    );
    for (names, dispositions, expected) in [
        (MESSAGE_KIND_NAMES, MESSAGE_KIND_DISPOSITIONS, 61),
        (MEDIA_KIND_NAMES, MEDIA_KIND_DISPOSITIONS, 21),
        (UPDATE_KIND_NAMES, UPDATE_KIND_DISPOSITIONS, 30),
    ] {
        let documented = dispositions
            .iter()
            .map(|(name, disposition)| {
                assert!(
                    !disposition.is_empty(),
                    "{name} needs an explicit disposition"
                );
                *name
            })
            .collect::<std::collections::BTreeSet<_>>();
        let variants = names
            .iter()
            .copied()
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(dispositions.len(), expected);
        assert_eq!(
            documented.len(),
            expected,
            "disposition map must be one-to-one"
        );
        assert_eq!(documented, variants, "each pinned variant needs a decision");
    }

    let service_events = MESSAGE_KIND_DISPOSITIONS
        .iter()
        .filter(|(name, _)| !matches!(*name, "Common" | "Empty" | "Unknown"));
    let mut service_event_count = 0;
    for (name, disposition) in service_events {
        service_event_count += 1;
        assert_eq!(
            *disposition, "private_raw_only",
            "service event {name} must stay excluded from structured public output"
        );
    }
    assert_eq!(service_event_count, 58);

    let expected_inventory = MESSAGE_KIND_DISPOSITIONS
        .iter()
        .map(|(name, disposition)| ("MessageKind", *name, *disposition))
        .chain(
            MEDIA_KIND_DISPOSITIONS
                .iter()
                .map(|(name, disposition)| ("MediaKind", *name, *disposition)),
        )
        .chain(
            UPDATE_KIND_DISPOSITIONS
                .iter()
                .map(|(name, disposition)| ("UpdateKind", *name, *disposition)),
        )
        .chain(
            RICH_BLOCK_KIND_NAMES
                .iter()
                .map(|name| ("RichBlockKind", *name, "safe_paged_block_projection")),
        )
        .collect::<std::collections::BTreeSet<_>>();
    let csv_inventory = include_str!("../../docs/MCP_TELEGRAM_CONTENT_INVENTORY.csv");
    let documented_inventory = csv_inventory
        .lines()
        .skip(1)
        .map(|line| {
            let mut columns = line.splitn(4, ',');
            let family = columns.next().expect("inventory row has family");
            let variant = columns.next().expect("inventory row has variant");
            let disposition = columns.next().expect("inventory row has disposition");
            let decision = columns.next().expect("inventory row has decision");
            assert!(!decision.is_empty(), "{family}::{variant} needs a decision");
            (family, variant, disposition)
        })
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(documented_inventory.len(), 136);
    assert_eq!(documented_inventory, expected_inventory);

    let message: Message = serde_json::from_value(serde_json::json!({
        "message_id": 1,
        "date": 1_700_000_000,
        "chat": {"id": -10042, "type": "supergroup"},
        "text": "inventory"
    }))
    .unwrap();
    assert_eq!(message_kind_name(&message.kind), "Common");

    let unknown: Message = serde_json::from_value(serde_json::json!({
        "message_id": 2,
        "date": 1_700_000_001,
        "chat": {"id": -10042, "type": "supergroup"},
        "future_content_kind": {"value": 1}
    }))
    .unwrap();
    assert_eq!(message_kind_name(&unknown.kind), "Unknown");
    assert_eq!(message_kind_disposition(&unknown.kind), "private_raw_only");
    assert_eq!(message_kind_disposition(&message.kind), "public_projected");
    let MessageKind::Common(common) = &message.kind else {
        unreachable!()
    };
    assert_eq!(media_kind_name(&common.media_kind), "Text");
    assert_eq!(
        media_kind_disposition(&common.media_kind),
        "text_searchable"
    );
    assert_eq!(
        update_kind_name(&UpdateKind::Error(serde_json::Value::Null)),
        "Error"
    );
    assert_eq!(
        update_kind_disposition(&UpdateKind::Error(serde_json::Value::Null)),
        "no_general_public_ingest"
    );
}

pub(crate) fn pinned_update_fixtures() -> Vec<(&'static str, serde_json::Value)> {
    use serde_json::{Value, json};

    let user = json!({"id": 7, "is_bot": false, "first_name": "Fixture"});
    let chat = json!({"id": 7, "type": "private", "first_name": "Fixture"});
    let message = json!({"message_id": 1, "date": 1, "chat": chat, "text": "fixture"});
    let member = json!({"status": "member", "user": user});
    let boost_source = json!({"source": "premium", "user": user});
    let message_reaction = json!({
        "chat": chat, "message_id": 1, "user": user, "date": 1,
        "old_reaction": [], "new_reaction": []
    });
    let member_change = json!({
        "chat": chat, "from": user, "date": 1,
        "old_chat_member": member, "new_chat_member": member
    });
    let query_type = json!({"type": "data"});

    // Keep this table in lockstep with UPDATE_KIND_DISPOSITIONS above. The
    // discriminator check catches missing/incorrect wire names; equality
    // after serialization catches lossy parsing and non-canonical fixtures.
    let fixtures: Vec<(&str, Value)> = vec![
        ("Message", json!({"message": message})),
        ("EditedMessage", json!({"edited_message": message})),
        ("ChannelPost", json!({"channel_post": message})),
        ("EditedChannelPost", json!({"edited_channel_post": message})),
        ("GuestMessage", json!({"guest_message": message})),
        (
            "BusinessConnection",
            json!({"business_connection": {
                "id": "connection", "user": user, "user_chat_id": 7, "date": 1, "is_enabled": true
            }}),
        ),
        ("BusinessMessage", json!({"business_message": message})),
        (
            "EditedBusinessMessage",
            json!({"edited_business_message": message}),
        ),
        (
            "DeletedBusinessMessages",
            json!({"deleted_business_messages": {
                "business_connection_id": "connection", "chat": chat, "message_ids": [1]
            }}),
        ),
        (
            "ManagedBot",
            json!({"managed_bot": {"user": user, "bot": {"id": 8, "is_bot": true, "first_name": "Bot"}}}),
        ),
        (
            "Subscription",
            json!({"subscription": {"user": user, "invoice_payload": "p", "state": "active"}}),
        ),
        (
            "MessageReaction",
            json!({"message_reaction": message_reaction}),
        ),
        (
            "MessageReactionCount",
            json!({"message_reaction_count": {
                "chat": chat, "message_id": 1, "date": 1, "reactions": []
            }}),
        ),
        (
            "InlineQuery",
            json!({"inline_query": {"id": "q", "from": user, "query": "", "offset": ""}}),
        ),
        (
            "ChosenInlineResult",
            json!({"chosen_inline_result": {
                "result_id": "r", "from": user, "query": ""
            }}),
        ),
        (
            "CallbackQuery",
            json!({"callback_query": {
                "id": "q", "from": user, "chat_instance": "c", "data": "x"
            }}),
        ),
        (
            "ShippingQuery",
            json!({"shipping_query": {
                "id": "q", "from": user, "invoice_payload": "p",
                "shipping_address": {"country_code": "US", "state": "CA", "city": "LA", "street_line1": "1", "street_line2": "", "post_code": "90001"}
            }}),
        ),
        (
            "PreCheckoutQuery",
            json!({"pre_checkout_query": {
                "id": "q", "from": user, "currency": "XTR", "total_amount": 1, "invoice_payload": "p"
            }}),
        ),
        (
            "PurchasedPaidMedia",
            json!({"purchased_paid_media": {"from": user, "paid_media_payload": "p"}}),
        ),
        (
            "Poll",
            json!({"poll": {
                "id": "p", "question": "Q?", "options": [{"text": "A", "voter_count": 0}],
                "is_closed": false, "total_voter_count": 0, "is_anonymous": true,
                "type": "regular", "allows_multiple_answers": false
            }}),
        ),
        (
            "PollAnswer",
            json!({"poll_answer": {"poll_id": "p", "user": user, "option_ids": []}}),
        ),
        ("MyChatMember", json!({"my_chat_member": member_change})),
        ("ChatMember", json!({"chat_member": member_change})),
        (
            "ChatJoinRequest",
            json!({"chat_join_request": {
                "chat": chat, "from": user, "user_chat_id": 7, "date": 1
            }}),
        ),
        (
            "ChatBoost",
            json!({"chat_boost": {"chat": chat, "boost": {
                "boost_id": "b", "add_date": 1, "expiration_date": 2, "source": boost_source
            }}}),
        ),
        (
            "RemovedChatBoost",
            json!({"removed_chat_boost": {
                "chat": chat, "boost_id": "b", "remove_date": 1, "source": boost_source
            }}),
        ),
        (
            "StoppedMessageGeneration",
            json!({"stopped_message_generation": {
                "chat": chat, "draft_id": "1"
            }}),
        ),
        (
            "WidgetQuery",
            json!({"widget_query": {
                "id": "q", "from": user, "chat_instance": "c", "type": query_type, "data": "x"
            }}),
        ),
        (
            "SharedWidgetQuery",
            json!({"shared_widget_query": {
                "id": "q", "from": user, "type": query_type, "data": "x", "widget_id": "w"
            }}),
        ),
        ("Error", json!({"unknown_update": {"opaque": true}})),
    ];

    fixtures
}

#[test]
fn every_pinned_update_kind_has_a_canonical_wire_fixture() {
    let fixtures = pinned_update_fixtures();
    assert_eq!(fixtures.len(), UPDATE_KIND_NAMES.len());
    let fixture_names = fixtures
        .iter()
        .map(|(name, _)| *name)
        .collect::<std::collections::BTreeSet<_>>();
    let inventory_names = UPDATE_KIND_NAMES.iter().copied().collect();
    assert_eq!(
        fixture_names, inventory_names,
        "fixture set must match inventory"
    );
    for (expected_name, fixture) in fixtures {
        let fixture_json = fixture.to_string();
        let update: teloxide::types::UpdateKind = serde_json::from_str(&fixture_json)
            .unwrap_or_else(|error| panic!("{expected_name} fixture failed to decode: {error}"));
        assert_eq!(update_kind_name(&update), expected_name);
        let canonical = serde_json::to_value(&update).expect("serialize UpdateKind");
        let canonical_json = canonical.to_string();
        let round_trip: teloxide::types::UpdateKind = serde_json::from_str(&canonical_json)
            .unwrap_or_else(|error| panic!("{expected_name} canonical JSON failed: {error}"));
        assert_eq!(
            round_trip, update,
            "{expected_name} roundtrip changed the typed update"
        );
        assert_eq!(
            serde_json::to_value(round_trip).expect("serialize roundtrip"),
            canonical,
            "{expected_name} roundtrip changed canonical JSON"
        );
    }
}

#[test]
fn every_pinned_media_kind_has_a_canonical_wire_fixture() {
    use serde_json::{Value, json};

    let file = json!({"file_id": "file", "file_unique_id": "unique", "file_size": 1});
    let photo = json!([{
        "file_id": "photo", "file_unique_id": "photo_unique", "file_size": 1,
        "width": 1, "height": 1
    }]);
    let location = json!({"longitude": 1.0, "latitude": 2.0});
    let video = json!({
        "file_id": "video", "file_unique_id": "video_unique", "file_size": 1,
        "width": 1, "height": 1, "duration": 1
    });
    let poll = json!({
        "id": "poll", "question": "Q?", "options": [{"text": "A", "voter_count": 0}],
        "is_closed": false, "total_voter_count": 0, "is_anonymous": true,
        "type": "regular", "allows_multiple_answers": false
    });
    let fixtures: Vec<(&str, Value)> = vec![
        (
            "Animation",
            json!({"animation": {"file_id": "animation", "file_unique_id": "animation_unique", "file_size": 1, "width": 1, "height": 1, "duration": 1}}),
        ),
        (
            "Audio",
            json!({"audio": {"file_id": "audio", "file_unique_id": "audio_unique", "file_size": 1, "duration": 1}}),
        ),
        (
            "Contact",
            json!({"contact": {"phone_number": "+10000000000", "first_name": "Fixture"}}),
        ),
        ("Document", json!({"document": file})),
        (
            "PaidMedia",
            json!({"paid_media": {"star_count": 1, "paid_media": [{"type": "preview"}]}}),
        ),
        (
            "Game",
            json!({"game": {"title": "Fixture", "description": "Fixture", "photo": []}}),
        ),
        (
            "Venue",
            json!({"venue": {"location": location, "title": "Fixture", "address": "Fixture"}}),
        ),
        ("Location", json!({"location": location})),
        ("Photo", json!({"photo": photo})),
        (
            "LivePhoto",
            json!({"live_photo": {"file_id": "live", "file_unique_id": "live_unique", "width": 1, "height": 1, "duration": 1}}),
        ),
        ("RichMessage", json!({"rich_message": {"blocks": []}})),
        ("Widget", json!({"widget": {"html": "<b>fixture</b>"}})),
        ("Poll", json!({"poll": poll})),
        (
            "Checklist",
            json!({"checklist": {"title": "Fixture", "tasks": []}}),
        ),
        (
            "Sticker",
            json!({"sticker": {"file_id": "sticker", "file_unique_id": "sticker_unique", "file_size": 1, "width": 512, "height": 512, "type": "regular", "is_animated": false, "is_video": false}}),
        ),
        (
            "Story",
            json!({"story": {"id": 1, "chat": {"id": 1, "type": "private", "first_name": "Fixture"}}}),
        ),
        ("Text", json!({"text": "fixture"})),
        ("Video", json!({"video": video})),
        (
            "VideoNote",
            json!({"video_note": {"file_id": "note", "file_unique_id": "note_unique", "file_size": 1, "length": 1, "duration": 1}}),
        ),
        (
            "Voice",
            json!({"voice": {"file_id": "voice", "file_unique_id": "voice_unique", "file_size": 1, "duration": 1}}),
        ),
        ("Migration", json!({"migrate_to_chat_id": -1001})),
    ];

    assert_eq!(fixtures.len(), MEDIA_KIND_NAMES.len());
    let fixture_names = fixtures
        .iter()
        .map(|(name, _)| *name)
        .collect::<std::collections::BTreeSet<_>>();
    let inventory_names = MEDIA_KIND_NAMES.iter().copied().collect();
    assert_eq!(
        fixture_names, inventory_names,
        "fixture set must match inventory"
    );

    for (expected_name, fixture) in fixtures {
        let fixture_json = fixture.to_string();
        let media: MediaKind = serde_json::from_str(&fixture_json)
            .unwrap_or_else(|error| panic!("{expected_name} fixture failed to decode: {error}"));
        assert_eq!(media_kind_name(&media), expected_name);
        let canonical = serde_json::to_value(&media).expect("serialize MediaKind");
        let canonical_json = canonical.to_string();
        let round_trip: MediaKind = serde_json::from_str(&canonical_json)
            .unwrap_or_else(|error| panic!("{expected_name} canonical JSON failed: {error}"));
        assert_eq!(round_trip, media, "{expected_name} typed roundtrip changed");
        assert_eq!(
            serde_json::to_value(round_trip).expect("serialize roundtrip"),
            canonical,
            "{expected_name} canonical JSON changed"
        );

        let mut message_json = json!({
            "message_id": 1,
            "date": 1,
            "chat": {"id": 7, "type": "private", "first_name": "Fixture"},
            "from": {"id": 7, "is_bot": false, "first_name": "Fixture"}
        });
        let fields = fixture
            .as_object()
            .expect("each media fixture is a Bot API object");
        for (key, value) in fields {
            message_json[key] = value.clone();
        }
        let message: Message = serde_json::from_value(message_json).unwrap_or_else(|error| {
            panic!("{expected_name} fixture failed to decode as Message: {error}")
        });
        let MessageKind::Common(common) = &message.kind else {
            panic!("{expected_name} fixture must decode as MessageKind::Common")
        };
        assert_eq!(media_kind_name(&common.media_kind), expected_name);
        let canonical_message = serde_json::to_value(&message).expect("serialize Message");
        let restored_message: Message = serde_json::from_value(canonical_message.clone())
            .unwrap_or_else(|error| {
                panic!("{expected_name} Message canonical JSON failed: {error}")
            });
        assert_eq!(
            restored_message, message,
            "{expected_name} Message roundtrip changed"
        );
        assert_eq!(
            serde_json::to_value(restored_message).expect("serialize restored Message"),
            canonical_message,
            "{expected_name} Message canonical JSON changed"
        );
    }
}
