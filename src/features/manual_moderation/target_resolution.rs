//! Чистая логика сборки целей команды модерации из разрешённых входов.
//!
//! Грамматика команд (`ParsedCommand`) и lookup'ы (PG `find_username`,
//! live-проверка в Telegram-адаптере) остаются снаружи: сюда приходят
//! уже разрешённые numeric id с provenance, здесь — валидация,
//! дедупликация со строгой username-проверкой и лимит батча.

use super::types::BatchTarget;

/// Один разрешённый вход цели. Username-имя здесь уже нормализовано
/// вызывающим адаптером (lowercase, без `@`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedTargetInput {
    Username { username: String, user_id: i64 },
    Numeric(i64),
    Reply(i64),
}

impl ResolvedTargetInput {
    fn into_target(self) -> BatchTarget {
        match self {
            ResolvedTargetInput::Username { username, user_id } => {
                BatchTarget::username(user_id, username)
            }
            ResolvedTargetInput::Numeric(user_id) => BatchTarget::numeric(user_id),
            ResolvedTargetInput::Reply(user_id) => BatchTarget::reply(user_id),
        }
    }

    fn user_id(&self) -> i64 {
        match self {
            ResolvedTargetInput::Username { user_id, .. }
            | ResolvedTargetInput::Numeric(user_id)
            | ResolvedTargetInput::Reply(user_id) => *user_id,
        }
    }
}

/// Собирает цели в порядке входов (reply-вход вызывающий кладёт последним,
/// как раньше). Ошибки — пользовательские тексты прежнего адаптера.
pub fn build_targets(
    inputs: Vec<ResolvedTargetInput>,
    max_targets: usize,
    is_channel_proxy: impl Fn(i64) -> bool,
) -> Result<Vec<BatchTarget>, String> {
    let mut targets: Vec<BatchTarget> = Vec::new();
    for input in inputs {
        let user_id = input.user_id();
        if is_channel_proxy(user_id) {
            return Err(
                "Это технический отправитель канала. Используй /ban или /unban по reply на комментарий канала."
                    .to_string(),
            );
        }
        if user_id <= 0 {
            return Err("Telegram ID должен быть положительным".to_string());
        }
        merge_target(&mut targets, input.into_target())?;
    }
    if targets.len() > max_targets {
        return Err(format!(
            "за один раз можно указать не больше {max_targets} пользователей"
        ));
    }
    Ok(targets)
}

fn merge_target(targets: &mut Vec<BatchTarget>, incoming: BatchTarget) -> Result<(), String> {
    if let Some(existing) = targets
        .iter_mut()
        .find(|existing| existing.user_id == incoming.user_id)
    {
        // Username в той же команде — более строгий provenance: сохраняем
        // live ownership check, даже если тот же numeric ID дан отдельно.
        if incoming.requested_username().is_some() {
            if existing.requested_username().is_some()
                && existing.requested_username() != incoming.requested_username()
            {
                return Err(
                    "для одного пользователя указаны разные username; используй reply или Telegram ID"
                        .to_string(),
                );
            }
            *existing = incoming;
        }
        return Ok(());
    }
    targets.push(incoming);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_proxy(_: i64) -> bool {
        false
    }

    #[test]
    fn username_provenance_wins_over_numeric_duplicate() {
        let targets = build_targets(
            vec![
                ResolvedTargetInput::Numeric(42),
                ResolvedTargetInput::Username {
                    username: "artem".to_string(),
                    user_id: 42,
                },
            ],
            10,
            no_proxy,
        )
        .unwrap();
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].requested_username(), Some("artem"));
    }

    #[test]
    fn conflicting_usernames_for_one_user_are_rejected() {
        let error = build_targets(
            vec![
                ResolvedTargetInput::Username {
                    username: "artem".to_string(),
                    user_id: 42,
                },
                ResolvedTargetInput::Username {
                    username: "other".to_string(),
                    user_id: 42,
                },
            ],
            10,
            no_proxy,
        )
        .unwrap_err();
        assert!(error.contains("разные username"), "{error}");
    }

    #[test]
    fn same_username_twice_deduplicates() {
        let targets = build_targets(
            vec![
                ResolvedTargetInput::Username {
                    username: "artem".to_string(),
                    user_id: 42,
                },
                ResolvedTargetInput::Username {
                    username: "artem".to_string(),
                    user_id: 42,
                },
                ResolvedTargetInput::Reply(7),
            ],
            10,
            no_proxy,
        )
        .unwrap();
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[1].user_id, 7);
    }

    #[test]
    fn channel_proxy_and_nonpositive_rejected() {
        let proxy_error =
            build_targets(vec![ResolvedTargetInput::Numeric(-5)], 10, |id| id < 0).unwrap_err();
        assert!(
            proxy_error.contains("технический отправитель"),
            "{proxy_error}"
        );
        let positive_error =
            build_targets(vec![ResolvedTargetInput::Numeric(0)], 10, no_proxy).unwrap_err();
        assert!(positive_error.contains("положительным"), "{positive_error}");
    }

    #[test]
    fn batch_limit_applies_after_dedup() {
        let targets = build_targets(
            vec![
                ResolvedTargetInput::Numeric(1),
                ResolvedTargetInput::Numeric(1),
                ResolvedTargetInput::Numeric(2),
            ],
            2,
            no_proxy,
        )
        .unwrap();
        assert_eq!(targets.len(), 2);
        let error = build_targets(
            vec![
                ResolvedTargetInput::Numeric(1),
                ResolvedTargetInput::Numeric(2),
                ResolvedTargetInput::Numeric(3),
            ],
            2,
            no_proxy,
        )
        .unwrap_err();
        assert!(error.contains("не больше 2"), "{error}");
    }
}
