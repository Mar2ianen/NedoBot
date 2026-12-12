use sqlx::PgPool;
use teloxide::prelude::*;

use crate::telegram::html::{Html, bold, lines, paragraphs};
use crate::telegram::service_messages::{self, MessageAudience};

pub async fn send_memory_notes(
    bot: &teloxide::adaptors::DefaultParseMode<Bot>,
    chat_id: ChatId,
    pool: &PgPool,
    audience: Option<MessageAudience>,
) -> ResponseResult<()> {
    let Some(audience) = audience else {
        return Ok(());
    };
    let notes = sqlx::query_as::<_, (i32, Option<String>, Vec<String>, String)>(
        r#"
        select source_message_id, summary, entities, status
        from post_history_entries
        order by created_at desc
        limit 5
        "#,
    )
    .fetch_all(pool)
    .await
    .map_err(|err| {
        tracing::error!(%err, "failed to load memory notes");
        teloxide::RequestError::Io(std::io::Error::other("memory check failed").into())
    })?;

    if notes.is_empty() {
        service_messages::send_html(bot, chat_id, "Память пока пустая.", audience).await?;
        return Ok(());
    }

    let text = paragraphs(notes.into_iter().map(
        |(source_message_id, summary, entities, status)| {
            lines([
                bold(format!("Пост {source_message_id}")),
                Html::text(summary.unwrap_or_else(|| "Без RAG-карточки".to_string())),
                Html::text(status_line(&status, &entities)),
            ])
        },
    ))
    .into_string();

    service_messages::send_html(bot, chat_id, text, audience).await?;

    Ok(())
}

/// D17: внутреннее имя статуса (pending/processing/…) не показываем
/// пользователю как есть — только человекочитаемую подпись. Неизвестные
/// значения не протекают в вывод.
fn status_label(status: &str) -> &'static str {
    match status {
        "ready" => "готово",
        "pending" => "в очереди",
        "processing" => "обрабатывается",
        "retry" => "ждёт повторной обработки",
        "failed" => "не удалось обработать",
        "ignored" => "пропущено",
        _ => "статус неизвестен",
    }
}

fn status_line(status: &str, entities: &[String]) -> String {
    let label = status_label(status);
    if entities.is_empty() {
        label.to_owned()
    } else {
        format!("{label} · {}", entities.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::{status_label, status_line};

    #[test]
    fn status_labels_are_human_readable_and_closed() {
        for (raw, label) in [
            ("ready", "готово"),
            ("pending", "в очереди"),
            ("processing", "обрабатывается"),
            ("retry", "ждёт повторной обработки"),
            ("failed", "не удалось обработать"),
            ("ignored", "пропущено"),
        ] {
            assert_eq!(status_label(raw), label);
            assert!(!label.contains(['_', '{', '}']), "{label}");
        }
        assert_eq!(status_label("http_503"), "статус неизвестен");
        assert_eq!(status_label(""), "статус неизвестен");
    }

    #[test]
    fn status_line_joins_entities_only_when_present() {
        assert_eq!(status_line("ready", &[]), "готово");
        assert_eq!(
            status_line("ready", &["a".to_string(), "b".to_string()]),
            "готово · a, b"
        );
        assert_eq!(status_line("weird", &[]), "статус неизвестен");
    }
}
