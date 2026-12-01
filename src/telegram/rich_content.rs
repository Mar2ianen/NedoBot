//! Текстовая проекция typed RichMessage для истории, reply-контекста и модерации.
//! File IDs, callback data и скрытые thinking-блоки в проекцию не попадают.
use serde_json::{Value, json};
use teloxide::types::{
    MediaKind, Message, MessageKind, RichBlock, RichBlockCaption, RichBlockKind, RichMessage,
    RichText, RichTextButton, RichTextObject,
};

const PUBLIC_RICH_MAX_DEPTH: usize = 8;
const PUBLIC_RICH_MAX_NODES: usize = 512;
const PUBLIC_RICH_MAX_TEXT_CHARS: usize = 16_384;
pub(crate) const PUBLIC_RICH_PAGE_MAX_BLOCKS: usize = 20;
const PUBLIC_RICH_TYPE_MAX_CHARS: usize = 128;

#[derive(Default)]
pub(super) struct RichProjection {
    pub text: String,
    pub custom_emoji_ids: Vec<String>,
    pub custom_emoji_occurrences: Vec<(String, String)>,
    pub has_links: bool,
}

pub fn rich_message(message: &Message) -> Option<&RichMessage> {
    let MessageKind::Common(common) = &message.kind else {
        return None;
    };
    let MediaKind::RichMessage(media) = &common.media_kind else {
        return None;
    };
    Some(&media.rich_message)
}

pub(super) fn project(message: &RichMessage) -> RichProjection {
    project_blocks(&message.blocks)
}

/// Project one page of RichMessage blocks without exposing action payloads,
/// user objects, coordinates, or media identifiers.
pub fn public_projection(message: &RichMessage, offset: usize, limit: usize) -> Value {
    let limit = limit.clamp(1, PUBLIC_RICH_PAGE_MAX_BLOCKS);
    let mut budget = PublicRichBudget {
        nodes_left: PUBLIC_RICH_MAX_NODES,
        text_chars_left: PUBLIC_RICH_MAX_TEXT_CHARS,
    };
    let (blocks, consumed) = if offset < message.blocks.len() {
        public_root_page(&message.blocks[offset..], limit, &mut budget)
    } else {
        (Vec::new(), 0)
    };
    let next_offset = offset.saturating_add(consumed).min(message.blocks.len());
    let has_more = next_offset < message.blocks.len();
    json!({
        "is_rtl": message.is_rtl,
        "blocks": blocks,
        "total_blocks": message.blocks.len(),
        "has_more": has_more,
        "next_offset": has_more.then_some(next_offset),
    })
}

struct PublicRichBudget {
    nodes_left: usize,
    text_chars_left: usize,
}

impl PublicRichBudget {
    fn node(&mut self, depth: usize) -> bool {
        if depth >= PUBLIC_RICH_MAX_DEPTH || self.nodes_left == 0 {
            return false;
        }
        self.nodes_left -= 1;
        true
    }

    fn text(&mut self, value: &str) -> Value {
        let count = value.chars().count();
        let allowed = count.min(self.text_chars_left);
        self.text_chars_left -= allowed;
        let prefix = value.chars().take(allowed).collect::<String>();
        if allowed == count {
            Value::String(prefix)
        } else {
            json!({"text": prefix, "truncated": true, "omitted_chars": count - allowed})
        }
    }
}

fn public_blocks(blocks: &[RichBlock], depth: usize, budget: &mut PublicRichBudget) -> Vec<Value> {
    let mut output = Vec::with_capacity(blocks.len().min(PUBLIC_RICH_PAGE_MAX_BLOCKS));
    for (index, block) in blocks.iter().enumerate() {
        if !budget.node(depth) {
            output.push(json!({"type":"omitted","reason":"projection_budget"}));
            break;
        }
        output.push(public_block(block, depth + 1, budget));
        if output.len() >= PUBLIC_RICH_PAGE_MAX_BLOCKS && index + 1 < blocks.len() {
            output.push(json!({"type":"omitted","reason":"block_limit"}));
            break;
        }
    }
    output
}

/// Project top-level blocks while keeping the cursor tied to roots actually
/// visited. Nested content may be explicitly marked as omitted when a page's
/// node/text budget runs out; the cursor continues at the next unvisited root.
fn public_root_page(
    blocks: &[RichBlock],
    limit: usize,
    budget: &mut PublicRichBudget,
) -> (Vec<Value>, usize) {
    let mut output = Vec::with_capacity(blocks.len().min(limit));
    let mut consumed = 0;
    for block in blocks.iter().take(limit) {
        if !budget.node(0) {
            break;
        }
        output.push(public_block(block, 1, budget));
        consumed += 1;
        if budget.nodes_left == 0 {
            break;
        }
    }
    (output, consumed)
}

fn public_caption(
    caption: &Option<RichBlockCaption>,
    depth: usize,
    budget: &mut PublicRichBudget,
) -> Value {
    caption.as_ref().map_or(Value::Null, |caption| {
        json!({
            "text": public_text(&caption.text, depth + 1, budget),
            "credit": caption.credit.as_ref().map(|credit| public_text(credit, depth + 1, budget)),
        })
    })
}

fn public_block(block: &RichBlock, depth: usize, budget: &mut PublicRichBudget) -> Value {
    let RichBlock::Known(block) = block else {
        let original_type = match block {
            RichBlock::Unknown(value) => value.get("type").and_then(Value::as_str),
            RichBlock::Known(_) => None,
        };
        let (original_type, original_type_truncated) = original_type
            .map(bounded_type_name)
            .map_or((None, false), |(name, truncated)| (Some(name), truncated));
        return json!({"type":"unknown","original_type":original_type,"original_type_truncated":original_type_truncated,"omitted":true});
    };
    match block.as_ref() {
        RichBlockKind::Paragraph(value) => {
            json!({"type":"paragraph","text":public_text(&value.text, depth, budget)})
        }
        RichBlockKind::Heading(value) => {
            json!({"type":"heading","size":value.size,"text":public_text(&value.text, depth, budget)})
        }
        RichBlockKind::Pre(value) => {
            json!({"type":"pre","language":value.language,"text":public_text(&value.text, depth, budget)})
        }
        RichBlockKind::Footer(value) => {
            json!({"type":"footer","text":public_text(&value.text, depth, budget)})
        }
        RichBlockKind::Divider(_) => json!({"type":"divider"}),
        RichBlockKind::MathematicalExpression(value) => {
            json!({"type":"mathematical_expression","expression":budget.text(&value.expression)})
        }
        RichBlockKind::Anchor(_) => json!({"type":"anchor","target_omitted":true}),
        RichBlockKind::List(value) => {
            let mut items = Vec::with_capacity(value.items.len().min(64));
            for item in value.items.iter().take(64) {
                if !budget.node(depth) {
                    items.push(json!({"omitted":true,"reason":"projection_budget"}));
                    break;
                }
                items.push(json!({
                    "label": budget.text(&item.label),
                    "blocks": public_blocks(&item.blocks, depth + 1, budget),
                    "has_checkbox": item.has_checkbox,
                    "is_checked": item.is_checked,
                    "value": item.value,
                    "type": item.type_field,
                }));
            }
            if value.items.len() > items.len() {
                items.push(json!({"omitted":true,"reason":"item_limit","count":value.items.len()-items.len()}));
            }
            json!({"type":"list","items":items})
        }
        RichBlockKind::Blockquote(value) => {
            json!({"type":"blockquote","blocks":public_blocks(&value.blocks, depth + 1, budget),"credit":value.credit.as_ref().map(|credit| public_text(credit, depth + 1, budget))})
        }
        RichBlockKind::ExpandableBlockquote(value) => {
            json!({"type":"expandable_blockquote","blocks":public_blocks(&value.blocks, depth + 1, budget),"credit":value.credit.as_ref().map(|credit| public_text(credit, depth + 1, budget))})
        }
        RichBlockKind::Pullquote(value) => {
            json!({"type":"pullquote","text":public_text(&value.text, depth, budget),"credit":value.credit.as_ref().map(|credit| public_text(credit, depth + 1, budget))})
        }
        RichBlockKind::Collage(value) => {
            json!({"type":"collage","blocks":public_blocks(&value.blocks, depth + 1, budget),"caption":public_caption(&value.caption, depth, budget)})
        }
        RichBlockKind::Slideshow(value) => {
            json!({"type":"slideshow","blocks":public_blocks(&value.blocks, depth + 1, budget),"caption":public_caption(&value.caption, depth, budget)})
        }
        RichBlockKind::Table(value) => {
            let mut rows = Vec::with_capacity(value.cells.len().min(64));
            for row in value.cells.iter().take(64) {
                let mut cells = Vec::with_capacity(row.len().min(64));
                for cell in row.iter().take(64) {
                    if !budget.node(depth) {
                        cells.push(json!({"omitted":true,"reason":"projection_budget"}));
                        break;
                    }
                    cells.push(json!({
                        "text":cell.text.as_ref().map(|text| public_text(text, depth + 1, budget)),
                        "is_header":cell.is_header,
                        "colspan":cell.colspan,
                        "rowspan":cell.rowspan,
                        "align":budget.text(&cell.align),
                        "valign":budget.text(&cell.valign),
                    }));
                }
                rows.push(Value::Array(cells));
            }
            json!({"type":"table","cells":rows,"is_bordered":value.is_bordered,"is_striped":value.is_striped,"is_compact":value.is_compact,"caption":value.caption.as_ref().map(|text| public_text(text, depth + 1, budget))})
        }
        RichBlockKind::Buttons(value) => {
            let buttons = value
                .buttons
                .iter()
                .take(64)
                .map(|button| {
                    json!({
                        "text": public_text(&button.text, depth + 1, budget),
                        "style": button.style,
                        "action_omitted": true,
                    })
                })
                .collect::<Vec<_>>();
            json!({"type":"buttons","buttons":buttons,"align":value.align,"actions_omitted":true,"omitted_buttons":value.buttons.len().saturating_sub(buttons.len())})
        }
        RichBlockKind::Document(value) => {
            json!({"type":"document","has_attachment":true,"caption":public_caption(&value.caption, depth, budget)})
        }
        RichBlockKind::Details(value) => {
            json!({"type":"details","summary":public_text(&value.summary, depth, budget),"blocks":public_blocks(&value.blocks, depth + 1, budget),"is_open":value.is_open})
        }
        RichBlockKind::Map(value) => {
            json!({"type":"map","zoom":value.zoom,"width":value.width,"height":value.height,"location_redacted":true,"caption":public_caption(&value.caption, depth, budget)})
        }
        RichBlockKind::Animation(value) => {
            json!({"type":"animation","has_attachment":true,"has_spoiler":value.has_spoiler,"caption":public_caption(&value.caption, depth, budget)})
        }
        RichBlockKind::Audio(value) => {
            json!({"type":"audio","has_attachment":true,"caption":public_caption(&value.caption, depth, budget)})
        }
        RichBlockKind::Photo(value) => {
            json!({"type":"photo","has_attachment":true,"has_spoiler":value.has_spoiler,"caption":public_caption(&value.caption, depth, budget)})
        }
        RichBlockKind::Video(value) => {
            json!({"type":"video","has_attachment":true,"has_spoiler":value.has_spoiler,"caption":public_caption(&value.caption, depth, budget)})
        }
        RichBlockKind::VoiceNote(value) => {
            json!({"type":"voice_note","has_attachment":true,"caption":public_caption(&value.caption, depth, budget)})
        }
        RichBlockKind::Thinking(_) => json!({"type":"thinking","text_omitted":true}),
    }
}

fn public_text(text: &RichText, depth: usize, budget: &mut PublicRichBudget) -> Value {
    if depth >= PUBLIC_RICH_MAX_DEPTH || budget.nodes_left == 0 {
        return json!({"type":"omitted","reason":"projection_budget"});
    }
    budget.nodes_left -= 1;
    match text {
        RichText::Text(text) => budget.text(text),
        RichText::List(items) => {
            let mut output = Vec::with_capacity(items.len().min(128));
            for item in items.iter().take(128) {
                output.push(public_text(item, depth + 1, budget));
                if budget.nodes_left == 0 {
                    output.push(json!({"type":"omitted","reason":"projection_budget"}));
                    break;
                }
            }
            if items.len() > output.len() {
                output.push(json!({"type":"omitted","reason":"inline_item_limit","count":items.len()-output.len()}));
            }
            Value::Array(output)
        }
        RichText::Object(object) => public_text_object(object, depth + 1, budget),
    }
}

fn public_text_object(
    object: &RichTextObject,
    depth: usize,
    budget: &mut PublicRichBudget,
) -> Value {
    match object {
        RichTextObject::Bold(value) => {
            json!({"type":"bold","text":public_text(&value.text,depth,budget)})
        }
        RichTextObject::Italic(value) => {
            json!({"type":"italic","text":public_text(&value.text,depth,budget)})
        }
        RichTextObject::Underline(value) => {
            json!({"type":"underline","text":public_text(&value.text,depth,budget)})
        }
        RichTextObject::Strikethrough(value) => {
            json!({"type":"strikethrough","text":public_text(&value.text,depth,budget)})
        }
        RichTextObject::Spoiler(value) => {
            json!({"type":"spoiler","text":public_text(&value.text,depth,budget)})
        }
        RichTextObject::Subscript(value) => {
            json!({"type":"subscript","text":public_text(&value.text,depth,budget)})
        }
        RichTextObject::Superscript(value) => {
            json!({"type":"superscript","text":public_text(&value.text,depth,budget)})
        }
        RichTextObject::Marked(value) => {
            json!({"type":"marked","text":public_text(&value.text,depth,budget)})
        }
        RichTextObject::Code(value) => {
            json!({"type":"code","text":public_text(&value.text,depth,budget)})
        }
        RichTextObject::DateTime(value) => {
            json!({"type":"date_time","text":public_text(&value.text,depth,budget),"unix_time":value.unix_time,"date_time_format":budget.text(&value.date_time_format)})
        }
        RichTextObject::TextMention(value) => {
            json!({"type":"text_mention","text":public_text(&value.text,depth,budget),"user_redacted":true})
        }
        RichTextObject::CustomEmoji(value) => {
            json!({"type":"custom_emoji","custom_emoji_id":budget.text(&value.custom_emoji_id),"alternative_text":budget.text(&value.alternative_text)})
        }
        RichTextObject::MathematicalExpression(value) => {
            json!({"type":"mathematical_expression","expression":budget.text(&value.expression)})
        }
        RichTextObject::Url(value) => safe_link_text("url", &value.text, depth, budget),
        RichTextObject::EmailAddress(value) => {
            safe_link_text("email_address", &value.text, depth, budget)
        }
        RichTextObject::PhoneNumber(value) => {
            safe_link_text("phone_number", &value.text, depth, budget)
        }
        RichTextObject::BankCardNumber(value) => {
            safe_link_text("bank_card_number", &value.text, depth, budget)
        }
        RichTextObject::TonAddress(value) => {
            safe_link_text("ton_address", &value.text, depth, budget)
        }
        RichTextObject::Mention(value) => safe_link_text("mention", &value.text, depth, budget),
        RichTextObject::Hashtag(value) => safe_link_text("hashtag", &value.text, depth, budget),
        RichTextObject::Cashtag(value) => safe_link_text("cashtag", &value.text, depth, budget),
        RichTextObject::BotCommand(value) => {
            safe_link_text("bot_command", &value.text, depth, budget)
        }
        RichTextObject::Button(value) => {
            json!({"type":"button","text":public_text(&value.button.text,depth,budget),"action_omitted":true})
        }
        RichTextObject::Anchor(_) => json!({"type":"anchor","target_omitted":true}),
        RichTextObject::AnchorLink(value) => {
            safe_link_text("anchor_link", &value.text, depth, budget)
        }
        RichTextObject::Reference(value) => safe_link_text("reference", &value.text, depth, budget),
        RichTextObject::ReferenceLink(value) => {
            safe_link_text("reference_link", &value.text, depth, budget)
        }
        RichTextObject::Unknown(value) => {
            let original_type = value.get("type").and_then(Value::as_str);
            let (original_type, original_type_truncated) = original_type
                .map(bounded_type_name)
                .map_or((None, false), |(name, truncated)| (Some(name), truncated));
            json!({"type":"unknown","original_type":original_type,"original_type_truncated":original_type_truncated,"omitted":true})
        }
    }
}

fn bounded_type_name(value: &str) -> (String, bool) {
    let mut chars = value.chars();
    let prefix = chars
        .by_ref()
        .take(PUBLIC_RICH_TYPE_MAX_CHARS)
        .collect::<String>();
    let truncated = chars.next().is_some();
    (prefix, truncated)
}

fn safe_link_text(
    kind: &str,
    text: &RichText,
    depth: usize,
    budget: &mut PublicRichBudget,
) -> Value {
    json!({"type":kind,"text":public_text(text,depth,budget),"target_omitted":true})
}

pub(super) fn project_blocks(blocks: &[RichBlock]) -> RichProjection {
    let mut projection = RichProjection::default();
    projection.blocks(blocks);
    projection.text = projection.text.trim().to_owned();
    projection
}

pub(super) fn legacy_quote_text(blocks: &[RichBlock]) -> RichText {
    let mut parts = Vec::new();
    append_legacy_blocks(blocks, &mut parts);
    RichText::List(parts)
}

fn append_legacy_blocks(blocks: &[RichBlock], parts: &mut Vec<RichText>) {
    let mut first = true;
    for block in blocks {
        let start = parts.len();
        append_legacy_block(block, parts);
        if parts.len() > start {
            if !first {
                parts.insert(start, RichText::Text("\n".to_owned()));
            }
            first = false;
        }
    }
}

fn append_legacy_block(block: &RichBlock, parts: &mut Vec<RichText>) {
    let RichBlock::Known(block) = block else {
        return;
    };
    match block.as_ref() {
        RichBlockKind::Paragraph(value) => parts.push(value.text.clone()),
        RichBlockKind::Heading(value) => parts.push(value.text.clone()),
        RichBlockKind::Pre(value) => parts.push(value.text.clone()),
        RichBlockKind::Footer(value) => parts.push(value.text.clone()),
        RichBlockKind::MathematicalExpression(value) => {
            parts.push(RichText::Text(value.expression.clone()));
        }
        RichBlockKind::List(value) => {
            for (index, item) in value.items.iter().enumerate() {
                if index > 0 {
                    parts.push(RichText::Text("\n".to_owned()));
                }
                if !item.label.is_empty() {
                    parts.push(RichText::Text(item.label.clone()));
                    if !item.blocks.is_empty() {
                        parts.push(RichText::Text(" ".to_owned()));
                    }
                }
                append_legacy_blocks(&item.blocks, parts);
            }
        }
        RichBlockKind::Blockquote(value) => {
            append_legacy_blocks(&value.blocks, parts);
            append_legacy_credit(&value.credit, parts);
        }
        RichBlockKind::ExpandableBlockquote(value) => {
            append_legacy_blocks(&value.blocks, parts);
            append_legacy_credit(&value.credit, parts);
        }
        RichBlockKind::Pullquote(value) => {
            parts.push(value.text.clone());
            append_legacy_credit(&value.credit, parts);
        }
        RichBlockKind::Collage(value) => {
            append_legacy_blocks(&value.blocks, parts);
            append_legacy_caption(&value.caption, parts);
        }
        RichBlockKind::Slideshow(value) => {
            append_legacy_blocks(&value.blocks, parts);
            append_legacy_caption(&value.caption, parts);
        }
        RichBlockKind::Table(value) => {
            for (row_index, row) in value.cells.iter().enumerate() {
                if row_index > 0 {
                    parts.push(RichText::Text("\n".to_owned()));
                }
                for (index, cell) in row.iter().enumerate() {
                    if index > 0 {
                        parts.push(RichText::Text("\t".to_owned()));
                    }
                    if let Some(text) = &cell.text {
                        parts.push(text.clone());
                    }
                }
            }
            append_legacy_credit(&value.caption, parts);
        }
        RichBlockKind::Buttons(value) => {
            for (index, button) in value.buttons.iter().enumerate() {
                if index > 0 {
                    parts.push(RichText::Text("\n".to_owned()));
                }
                parts.push(RichText::Object(RichTextObject::Button(RichTextButton {
                    button: Box::new(button.clone()),
                })));
            }
        }
        RichBlockKind::Details(value) => {
            parts.push(value.summary.clone());
            if !value.blocks.is_empty() {
                parts.push(RichText::Text("\n".to_owned()));
            }
            append_legacy_blocks(&value.blocks, parts);
        }
        RichBlockKind::Document(value) => append_legacy_caption(&value.caption, parts),
        RichBlockKind::Map(value) => append_legacy_caption(&value.caption, parts),
        RichBlockKind::Animation(value) => append_legacy_caption(&value.caption, parts),
        RichBlockKind::Audio(value) => append_legacy_caption(&value.caption, parts),
        RichBlockKind::Photo(value) => append_legacy_caption(&value.caption, parts),
        RichBlockKind::Video(value) => append_legacy_caption(&value.caption, parts),
        RichBlockKind::VoiceNote(value) => append_legacy_caption(&value.caption, parts),
        RichBlockKind::Divider(_) | RichBlockKind::Anchor(_) | RichBlockKind::Thinking(_) => {}
    }
}

fn append_legacy_caption(caption: &Option<RichBlockCaption>, parts: &mut Vec<RichText>) {
    if let Some(caption) = caption {
        parts.push(caption.text.clone());
        append_legacy_credit(&caption.credit, parts);
    }
}

fn append_legacy_credit(credit: &Option<RichText>, parts: &mut Vec<RichText>) {
    if let Some(credit) = credit {
        if !parts.is_empty() {
            parts.push(RichText::Text("\n".to_owned()));
        }
        parts.push(credit.clone());
    }
}

impl RichProjection {
    fn inline(&mut self, text: &RichText) {
        match text {
            RichText::Text(text) => self.text.push_str(text),
            RichText::List(items) => items.iter().for_each(|item| self.inline(item)),
            RichText::Object(object) => match object {
                RichTextObject::Bold(v) => self.inline(&v.text),
                RichTextObject::Italic(v) => self.inline(&v.text),
                RichTextObject::Underline(v) => self.inline(&v.text),
                RichTextObject::Strikethrough(v) => self.inline(&v.text),
                RichTextObject::Spoiler(v) => self.inline(&v.text),
                RichTextObject::DateTime(v) => self.inline(&v.text),
                RichTextObject::TextMention(v) => self.inline(&v.text),
                RichTextObject::Subscript(v) => self.inline(&v.text),
                RichTextObject::Superscript(v) => self.inline(&v.text),
                RichTextObject::Marked(v) => self.inline(&v.text),
                RichTextObject::Code(v) => self.inline(&v.text),
                RichTextObject::CustomEmoji(v) => {
                    self.text.push_str(&v.alternative_text);
                    self.custom_emoji_ids.push(v.custom_emoji_id.clone());
                    self.custom_emoji_occurrences
                        .push((v.custom_emoji_id.clone(), v.alternative_text.clone()));
                }
                RichTextObject::MathematicalExpression(v) => self.text.push_str(&v.expression),
                RichTextObject::Url(v) => {
                    self.has_links = true;
                    self.inline(&v.text);
                }
                RichTextObject::EmailAddress(v) => self.inline(&v.text),
                RichTextObject::PhoneNumber(v) => self.inline(&v.text),
                RichTextObject::BankCardNumber(v) => self.inline(&v.text),
                RichTextObject::TonAddress(v) => self.inline(&v.text),
                RichTextObject::Mention(v) => self.inline(&v.text),
                RichTextObject::Hashtag(v) => self.inline(&v.text),
                RichTextObject::Cashtag(v) => self.inline(&v.text),
                RichTextObject::BotCommand(v) => self.inline(&v.text),
                RichTextObject::Button(v) => {
                    self.has_links |= v.button.url.is_some();
                    self.inline(&v.button.text);
                }
                RichTextObject::AnchorLink(v) => self.inline(&v.text),
                RichTextObject::Reference(v) => self.inline(&v.text),
                RichTextObject::ReferenceLink(v) => self.inline(&v.text),
                RichTextObject::Anchor(_) | RichTextObject::Unknown(_) => {}
            },
        }
    }

    fn caption(&mut self, caption: &Option<RichBlockCaption>) {
        if let Some(caption) = caption {
            self.inline(&caption.text);
            self.credit(&caption.credit);
        }
    }

    fn credit(&mut self, text: &Option<RichText>) {
        if let Some(text) = text {
            self.text.push('\n');
            self.inline(text);
        }
    }

    fn blocks(&mut self, blocks: &[RichBlock]) {
        for block in blocks {
            let RichBlock::Known(block) = block else {
                continue;
            };
            match block.as_ref() {
                RichBlockKind::Paragraph(v) => self.inline(&v.text),
                RichBlockKind::Heading(v) => self.inline(&v.text),
                RichBlockKind::Pre(v) => self.inline(&v.text),
                RichBlockKind::Footer(v) => self.inline(&v.text),
                RichBlockKind::MathematicalExpression(v) => self.text.push_str(&v.expression),
                RichBlockKind::List(v) => {
                    for item in &v.items {
                        self.text.push_str(&item.label);
                        self.text.push(' ');
                        self.blocks(&item.blocks);
                    }
                }
                RichBlockKind::Blockquote(v) => {
                    self.blocks(&v.blocks);
                    self.credit(&v.credit);
                }
                RichBlockKind::ExpandableBlockquote(v) => {
                    self.blocks(&v.blocks);
                    self.credit(&v.credit);
                }
                RichBlockKind::Pullquote(v) => {
                    self.inline(&v.text);
                    self.credit(&v.credit);
                }
                RichBlockKind::Collage(v) => {
                    self.blocks(&v.blocks);
                    self.caption(&v.caption);
                }
                RichBlockKind::Slideshow(v) => {
                    self.blocks(&v.blocks);
                    self.caption(&v.caption);
                }
                RichBlockKind::Table(v) => {
                    for row in &v.cells {
                        for (index, cell) in row.iter().enumerate() {
                            if index > 0 {
                                self.text.push('\t');
                            }
                            if let Some(text) = &cell.text {
                                self.inline(text);
                            }
                        }
                        self.text.push('\n');
                    }
                    self.credit(&v.caption);
                }
                RichBlockKind::Buttons(v) => {
                    for button in &v.buttons {
                        self.has_links |= button.url.is_some();
                        self.inline(&button.text);
                        self.text.push('\n');
                    }
                }
                RichBlockKind::Details(v) => {
                    self.inline(&v.summary);
                    self.text.push('\n');
                    self.blocks(&v.blocks);
                }
                RichBlockKind::Document(v) => self.caption(&v.caption),
                RichBlockKind::Map(v) => self.caption(&v.caption),
                RichBlockKind::Animation(v) => self.caption(&v.caption),
                RichBlockKind::Audio(v) => self.caption(&v.caption),
                RichBlockKind::Photo(v) => self.caption(&v.caption),
                RichBlockKind::Video(v) => self.caption(&v.caption),
                RichBlockKind::VoiceNote(v) => self.caption(&v.caption),
                RichBlockKind::Divider(_)
                | RichBlockKind::Anchor(_)
                | RichBlockKind::Thinking(_) => continue,
            }
            self.text.push('\n');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::telegram::type_inventory_tests::RICH_BLOCK_KIND_NAMES;
    use serde_json::json;

    fn rich_block_kind_name(block: &RichBlock) -> &'static str {
        let RichBlock::Known(kind) = block else {
            panic!("fixture must decode to a known rich block");
        };
        match kind.as_ref() {
            RichBlockKind::Paragraph(_) => "paragraph",
            RichBlockKind::Heading(_) => "heading",
            RichBlockKind::Pre(_) => "pre",
            RichBlockKind::Footer(_) => "footer",
            RichBlockKind::Divider(_) => "divider",
            RichBlockKind::MathematicalExpression(_) => "mathematical_expression",
            RichBlockKind::Anchor(_) => "anchor",
            RichBlockKind::List(_) => "list",
            RichBlockKind::Blockquote(_) => "blockquote",
            RichBlockKind::ExpandableBlockquote(_) => "expandable_blockquote",
            RichBlockKind::Pullquote(_) => "pullquote",
            RichBlockKind::Collage(_) => "collage",
            RichBlockKind::Slideshow(_) => "slideshow",
            RichBlockKind::Table(_) => "table",
            RichBlockKind::Buttons(_) => "buttons",
            RichBlockKind::Document(_) => "document",
            RichBlockKind::Details(_) => "details",
            RichBlockKind::Map(_) => "map",
            RichBlockKind::Animation(_) => "animation",
            RichBlockKind::Audio(_) => "audio",
            RichBlockKind::Photo(_) => "photo",
            RichBlockKind::Video(_) => "video",
            RichBlockKind::VoiceNote(_) => "voice_note",
            RichBlockKind::Thinking(_) => "thinking",
        }
    }

    #[test]
    fn preserves_ton_address_text_in_the_ingested_projection() {
        let rich: RichMessage = serde_json::from_value(json!({"blocks": [
            {"type":"paragraph", "text":{"type":"ton_address", "address":"EQsynthetic", "text":"Получатель"}}
        ]})).unwrap();
        assert_eq!(project(&rich).text, "Получатель");
    }

    #[test]
    fn legacy_quote_keeps_table_and_details_boundaries_and_button_targets() {
        let rich: RichMessage = serde_json::from_value(json!({"blocks": [
            {"type": "table", "cells": [[
                {"text": "A", "align": "left", "valign": "top"},
                {"text": "B", "align": "left", "valign": "top"}
            ], [
                {"text": "C", "align": "left", "valign": "top"},
                {"text": "D", "align": "left", "valign": "top"}
            ]]},
            {"type": "details", "summary": "Summary", "blocks": [
                {"type": "paragraph", "text": "Body"}
            ]},
            {"type": "buttons", "buttons": [
                {"text": "Open", "url": "https://example.org/a"},
                {"text": "Next", "url": "https://example.org/b"}
            ]}
        ]}))
        .unwrap();
        let legacy = legacy_quote_text(&rich.blocks);
        let mut projection = RichProjection::default();
        projection.inline(&legacy);
        assert_eq!(projection.text, "A\tB\nC\tD\nSummary\nBody\nOpen\nNext");
        assert!(projection.has_links);
        let wire = serde_json::to_value(legacy).unwrap();
        let targets: Vec<_> = wire
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|part| part.pointer("/button/url").and_then(|url| url.as_str()))
            .collect();
        assert_eq!(targets, ["https://example.org/a", "https://example.org/b"]);
    }

    #[test]
    fn projects_expandable_quotation_rich_blocks() {
        let rich: RichMessage = serde_json::from_value(json!({"blocks": [
            {
                "type": "expandable_blockquote",
                "blocks": [
                    {"type": "paragraph", "text": "Цитата"},
                    {"type": "paragraph", "text": {"type": "bold", "text": "Из блоков"}}
                ],
                "credit": "источник"
            }
        ]}))
        .unwrap();
        let result = project(&rich);
        assert_eq!(result.text, "Цитата\nИз блоков\n\nисточник");
    }

    #[test]
    fn public_rich_projection_keeps_tree_and_visible_text_but_redacts_private_payloads() {
        let rich: RichMessage = serde_json::from_value(json!({
            "is_rtl": false,
            "blocks": [
                {"type":"paragraph","text":[
                    {"type":"bold","text":"Visible"},
                    {"type":"custom_emoji","custom_emoji_id":"emoji-id-7","alternative_text":"✨"},
                    {"type":"url","text":"label","url":"https://secret.invalid/path"}
                ]},
                {"type":"expandable_blockquote","blocks":[
                    {"type":"list","items":[{"label":"A","blocks":[{"type":"paragraph","text":"Nested"}]}]}
                ]},
                {"type":"map","location":{"latitude":55.75,"longitude":37.61},"zoom":12,"width":320,"height":180},
                {"type":"buttons","buttons":[
                    {"text":"Open","url":"https://button.invalid","callback_data":"callback-secret"}
                ]},
                {"type":"photo","photo":[{"file_id":"file-secret","file_unique_id":"unique-secret","width":10,"height":10}]},
                {"type":"future_block","private_marker":"future-secret"},
                {"type":"thinking","text":"private-thinking-secret"}
            ]
        })).unwrap();

        let page = public_projection(&rich, 0, 20);
        assert_eq!(page["total_blocks"], 7);
        assert_eq!(page["has_more"], false);
        assert_eq!(page["blocks"][0]["type"], "paragraph");
        assert_eq!(page["blocks"][0]["text"][0]["text"], "Visible");
        assert_eq!(
            page["blocks"][0]["text"][1]["custom_emoji_id"],
            "emoji-id-7"
        );
        assert_eq!(page["blocks"][0]["text"][2]["text"], "label");
        assert_eq!(
            page["blocks"][1]["blocks"][0]["items"][0]["blocks"][0]["text"],
            "Nested"
        );
        assert_eq!(page["blocks"][2]["location_redacted"], true);
        assert_eq!(page["blocks"][3]["buttons"][0]["action_omitted"], true);
        assert_eq!(page["blocks"][4]["has_attachment"], true);
        assert_eq!(page["blocks"][5]["original_type"], "future_block");
        assert_eq!(page["blocks"][6]["text_omitted"], true);

        let serialized = page.to_string();
        for secret in [
            "secret.invalid",
            "callback-secret",
            "file-secret",
            "unique-secret",
            "55.75",
            "37.61",
            "future-secret",
            "private-thinking-secret",
        ] {
            assert!(
                !serialized.contains(secret),
                "private value leaked: {secret}"
            );
        }
    }

    #[test]
    fn every_known_rich_block_has_a_canonical_fixture_and_safe_public_projection() {
        let photo = json!([{
            "file_id": "rich-private-file",
            "file_unique_id": "rich-private-unique",
            "width": 10,
            "height": 10
        }]);
        let file = json!({
            "file_id": "rich-private-file",
            "file_unique_id": "rich-private-unique",
            "file_size": 1
        });
        let caption = json!({"text": "caption", "credit": "credit"});
        let fixtures = [
            ("paragraph", json!({"type":"paragraph","text":"marker"})),
            (
                "heading",
                json!({"type":"heading","text":"marker","size":1}),
            ),
            (
                "pre",
                json!({"type":"pre","text":"marker","language":"rust"}),
            ),
            ("footer", json!({"type":"footer","text":"marker"})),
            ("divider", json!({"type":"divider"})),
            (
                "mathematical_expression",
                json!({"type":"mathematical_expression","expression":"marker"}),
            ),
            (
                "anchor",
                json!({"type":"anchor","name":"rich-private-anchor"}),
            ),
            (
                "list",
                json!({"type":"list","items":[{"label":"item","blocks":[{"type":"paragraph","text":"marker"}]}]}),
            ),
            (
                "blockquote",
                json!({"type":"blockquote","blocks":[],"credit":null}),
            ),
            (
                "expandable_blockquote",
                json!({"type":"expandable_blockquote","blocks":[],"credit":null}),
            ),
            (
                "pullquote",
                json!({"type":"pullquote","text":"marker","credit":null}),
            ),
            (
                "collage",
                json!({"type":"collage","blocks":[],"caption":caption}),
            ),
            (
                "slideshow",
                json!({"type":"slideshow","blocks":[],"caption":caption}),
            ),
            (
                "table",
                json!({"type":"table","cells":[[{"text":"marker","align":"left","valign":"top"}]],"caption":"caption"}),
            ),
            (
                "buttons",
                json!({"type":"buttons","buttons":[{"text":"Open","url":"https://rich-private.invalid"}]}),
            ),
            (
                "document",
                json!({"type":"document","document":file,"caption":caption}),
            ),
            (
                "details",
                json!({"type":"details","summary":"summary","blocks":[{"type":"paragraph","text":"marker"}],"is_open":true}),
            ),
            (
                "map",
                json!({"type":"map","location":{"latitude":55.75,"longitude":37.61},"zoom":12,"width":320,"height":180,"caption":caption}),
            ),
            (
                "animation",
                json!({"type":"animation","animation":{"file_id":"rich-private-file","file_unique_id":"rich-private-unique","width":10,"height":10,"duration":1},"caption":caption}),
            ),
            (
                "audio",
                json!({"type":"audio","audio":{"file_id":"rich-private-file","file_unique_id":"rich-private-unique","duration":1},"caption":caption}),
            ),
            (
                "photo",
                json!({"type":"photo","photo":photo,"caption":caption}),
            ),
            (
                "video",
                json!({"type":"video","video":{"file_id":"rich-private-file","file_unique_id":"rich-private-unique","width":10,"height":10,"duration":1},"caption":caption}),
            ),
            (
                "voice_note",
                json!({"type":"voice_note","voice_note":{"file_id":"rich-private-file","file_unique_id":"rich-private-unique","duration":1},"caption":caption}),
            ),
            (
                "thinking",
                json!({"type":"thinking","text":"private marker"}),
            ),
        ];

        assert_eq!(fixtures.len(), RICH_BLOCK_KIND_NAMES.len());
        let mut seen = std::collections::BTreeSet::new();
        for (expected_type, raw) in fixtures {
            assert!(
                seen.insert(expected_type),
                "duplicate fixture {expected_type}"
            );
            let block: RichBlock = serde_json::from_value(raw.clone()).unwrap_or_else(|error| {
                panic!("{expected_type} fixture failed to decode: {error}")
            });
            assert!(
                matches!(block, RichBlock::Known(_)),
                "{expected_type} must be typed"
            );
            assert_eq!(rich_block_kind_name(&block), expected_type);
            let canonical = serde_json::to_value(&block).unwrap_or_else(|error| {
                panic!("{expected_type} fixture failed to serialize: {error}")
            });
            let round_trip: RichBlock =
                serde_json::from_value(canonical.clone()).unwrap_or_else(|error| {
                    panic!("{expected_type} canonical JSON failed to decode: {error}")
                });
            assert_eq!(
                serde_json::to_value(round_trip).unwrap(),
                canonical,
                "{expected_type} canonical JSON must be stable after round-trip"
            );

            let message: RichMessage = serde_json::from_value(json!({"blocks":[raw]}))
                .unwrap_or_else(|error| {
                    panic!("{expected_type} message failed to decode: {error}")
                });
            let page = public_projection(&message, 0, 1);
            assert_eq!(page["blocks"][0]["type"], expected_type);
            let public_json = page.to_string();
            for secret in [
                "rich-private-file",
                "rich-private-unique",
                "rich-private-anchor",
                "rich-private.invalid",
                "55.75",
                "37.61",
                "private marker",
            ] {
                assert!(
                    !public_json.contains(secret),
                    "{expected_type} projection exposed {secret}"
                );
            }
        }
        assert_eq!(
            seen,
            RICH_BLOCK_KIND_NAMES.iter().copied().collect(),
            "each known block variant needs exactly one canonical fixture"
        );
    }

    #[test]
    fn public_rich_projection_paginates_top_level_blocks_and_marks_budget_truncation() {
        let rich: RichMessage = serde_json::from_value(json!({"blocks":[
            {"type":"paragraph","text":"one"},
            {"type":"paragraph","text":"two"}
        ]}))
        .unwrap();
        let first = public_projection(&rich, 0, 1);
        assert_eq!(first["blocks"].as_array().unwrap().len(), 1);
        assert_eq!(first["blocks"][0]["text"], "one");
        assert_eq!(first["has_more"], true);
        assert_eq!(first["next_offset"], 1);
        let second = public_projection(&rich, 1, 1);
        assert_eq!(second["blocks"][0]["text"], "two");
        assert_eq!(second["has_more"], false);

        let long: RichMessage = serde_json::from_value(json!({
            "blocks":[{"type":"paragraph","text":"x".repeat(PUBLIC_RICH_MAX_TEXT_CHARS + 10)}]
        }))
        .unwrap();
        let bounded = public_projection(&long, 0, 1);
        assert_eq!(bounded["blocks"][0]["text"]["truncated"], true);
        assert_eq!(bounded["blocks"][0]["text"]["omitted_chars"], 10);
    }

    #[test]
    fn public_rich_cursor_advances_only_over_roots_actually_projected() {
        let dense_table_cells = (0..10)
            .map(|_| {
                (0..64)
                    .map(|index| {
                        json!({"text":format!("cell-{index}"),"align":"left","valign":"top"})
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let roots = (0..40)
            .map(|index| {
                if index == 0 {
                    json!({"type":"table","cells":dense_table_cells.clone()})
                } else {
                    json!({"type":"paragraph","text":format!("root-{index}")})
                }
            })
            .collect::<Vec<_>>();
        let rich: RichMessage = serde_json::from_value(json!({"blocks":roots})).unwrap();

        let first = public_projection(&rich, 0, PUBLIC_RICH_PAGE_MAX_BLOCKS);
        assert_eq!(first["blocks"].as_array().unwrap().len(), 1);
        assert_eq!(first["blocks"][0]["type"], "table");
        assert!(first["blocks"][0].to_string().contains("projection_budget"));
        assert_eq!(first["next_offset"], 1);

        let mut offset = 0;
        let mut visited = Vec::new();
        while offset < rich.blocks.len() {
            let page = public_projection(&rich, offset, PUBLIC_RICH_PAGE_MAX_BLOCKS);
            let projected = page["blocks"].as_array().unwrap();
            assert!(
                !projected.is_empty(),
                "every cursor page must make progress"
            );
            let next_offset = page["next_offset"]
                .as_u64()
                .map_or(rich.blocks.len(), |offset| offset as usize);
            assert_eq!(
                next_offset,
                offset + projected.len(),
                "the cursor must count only roots present in this page"
            );
            assert!(
                next_offset > offset,
                "the cursor must advance monotonically"
            );
            visited.extend(projected.iter().map(|block| block["type"].clone()));
            offset = next_offset;
        }
        assert_eq!(offset, rich.blocks.len());
        assert_eq!(visited.len(), rich.blocks.len());
        assert_eq!(visited.iter().filter(|kind| *kind == "table").count(), 1);
    }

    #[test]
    fn public_rich_projection_bounds_unknown_type_markers() {
        let long_type = "x".repeat(PUBLIC_RICH_TYPE_MAX_CHARS + 4);
        let rich: RichMessage = serde_json::from_value(json!({"blocks":[
            {"type":long_type,"private_payload":"must stay hidden"}
        ]}))
        .unwrap();
        let projected = public_projection(&rich, 0, 1);
        assert_eq!(projected["blocks"][0]["type"], "unknown");
        assert_eq!(
            projected["blocks"][0]["original_type"]
                .as_str()
                .unwrap()
                .len(),
            PUBLIC_RICH_TYPE_MAX_CHARS
        );
        assert_eq!(projected["blocks"][0]["original_type_truncated"], true);
        assert!(!projected.to_string().contains("private_payload"));
    }

    #[test]
    fn projects_nested_text_links_emoji_and_tables_without_private_metadata() {
        let rich: RichMessage = serde_json::from_value(json!({"blocks": [
            {"type":"heading","size":1,"text":{"type":"bold","text":"Ответ"}},
            {"type":"paragraph","text":["Найдено ",{"type":"url","url":"https://example.org","text":"82 сообщения"},
                {"type":"custom_emoji","custom_emoji_id":"123","alternative_text":"🙂"}]},
            {"type":"details","summary":"Контекст","blocks":[{"type":"paragraph","text":"Предыдущий вопрос"}]},
            {"type":"table","cells":[[{"text":"Автор","align":"left","valign":"top"},{"text":"Текст","align":"left","valign":"top"}]]},
            {"type":"thinking","text":"private reasoning"},
            {"type":"future_block","file_id":"secret","text":"unknown content"}
        ]})).unwrap();
        let projected = project(&rich);
        assert_eq!(
            projected.text,
            "Ответ\nНайдено 82 сообщения🙂\nКонтекст\nПредыдущий вопрос\n\nАвтор\tТекст"
        );
        assert_eq!(projected.custom_emoji_ids, ["123"]);
        assert_eq!(
            projected.custom_emoji_occurrences,
            [("123".into(), "🙂".into())]
        );
        assert!(projected.has_links);
        assert!(!projected.text.contains("private"));
        assert!(!projected.text.contains("secret"));
    }
}
