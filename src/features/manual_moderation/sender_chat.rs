//! Ручные channel sanctions в общем ledger (`target_kind='sender_chat'`),
//! без account spam labels и retry. Фаза 3 teloxide-moderation.
use chrono::{DateTime, Utc};
use sqlx::PgPool;

/// После этого возраста `started` уже не может принадлежать живому обработчику:
/// сам Telegram-вызов ограничен 15 секундами. Подтверждать более свежую
/// операцию опасно — reconciliation мог бы разойтись с ещё идущим запросом.
pub const STARTED_RECONCILE_GRACE_SECONDS: i64 = 120;

/// Bounded Telegram-выдача: 8 строк с коротким preview причины помещаются
/// в одно сообщение даже после HTML-экранирования.
pub const PENDING_PAGE_SIZE: i64 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Ban,
    Unban,
}
impl Action {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ban => "ban",
            Self::Unban => "unban",
        }
    }
}

/// Административное подтверждение фактического состояния в Telegram.
/// Это не повтор API-вызова, а фиксация уже проверенного вручную исхода.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    Applied,
    NotApplied,
}
impl Resolution {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Applied => "applied",
            Self::NotApplied => "not_applied",
        }
    }

    pub fn parse(value: &str) -> anyhow::Result<Self> {
        match value {
            "applied" => Ok(Self::Applied),
            "not_applied" => Ok(Self::NotApplied),
            _ => anyhow::bail!("подтверди состояние словом applied или not_applied"),
        }
    }
}

#[derive(Debug)]
pub struct Request<'a> {
    pub chat_id: i64,
    pub command_message_id: i32,
    pub sender_chat_id: i64,
    pub actor_user_id: i64,
    pub action: Action,
    pub reason: Option<&'a str>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Reservation {
    Started(i64),
    Succeeded,
    /// Команда уже подтверждена как невыполненная; повторять её нельзя.
    Failed,
    /// Исход этой же команды ещё не подтверждён.
    Uncertain(i64),
    /// У канала есть другая операция с неподтверждённым исходом.
    Busy(i64),
}

pub async fn reserve(pool: &PgPool, r: &Request<'_>) -> anyhow::Result<Reservation> {
    anyhow::ensure!(
        r.sender_chat_id < 0 && r.sender_chat_id != r.chat_id && r.actor_user_id > 0,
        "invalid channel target"
    );
    let mut tx = pool.begin().await?;
    lock_command(&mut tx, r.chat_id, r.command_message_id).await?;
    // Общий журнал: команда уже зарегистрирована батчем — проверяем,
    // sender-chat ли это батч и совпадают ли параметры.
    let existing: Option<(i64, i64, i64, String, Option<String>, String)> = sqlx::query_as(
        r#"select a.id, a.target_user_id, a.actor_user_id, a.action, a.reason, a.status
               from manual_moderation_batches b
               join manual_moderation_actions a on a.batch_id = b.id
               where b.chat_id = $1 and b.source_message_id = $2
                 and a.target_kind = 'sender_chat'"#,
    )
    .bind(r.chat_id)
    .bind(r.command_message_id)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((id, target, stored_actor, action, reason, status)) = existing {
        anyhow::ensure!(
            target == r.sender_chat_id
                && stored_actor == r.actor_user_id
                && action == r.action.as_str()
                && reason.as_deref() == r.reason,
            "channel command changed; send a new command"
        );
        return match status.as_str() {
            // Superseded/revoked повторной доставкой той же команды
            // не перевыполняем: исход команды был подтверждён.
            "applied" | "superseded" | "revoked" => Ok(Reservation::Succeeded),
            "failed" => Ok(Reservation::Failed),
            "pending" | "processing" | "unknown" => Ok(Reservation::Uncertain(id)),
            _ => anyhow::bail!("invalid channel operation status"),
        };
    }
    let user_command: bool = sqlx::query_scalar(
        "select exists(select 1 from manual_moderation_batches where chat_id=$1 and source_message_id=$2)",
    )
    .bind(r.chat_id)
    .bind(r.command_message_id)
    .fetch_one(&mut *tx)
    .await?;
    anyhow::ensure!(!user_command, "command already registered for a user");

    // Одновременные противоположные команды одной цели не выполняются параллельно.
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!(
            "manual-sender-chat:{}:{}",
            r.chat_id, r.sender_chat_id
        ))
        .execute(&mut *tx)
        .await?;
    let blocked: Option<i64> = sqlx::query_scalar(
        "select id from manual_moderation_actions where chat_id=$1 and target_kind='sender_chat' and target_user_id=$2 and status in ('processing','unknown') order by id desc limit 1",
    )
    .bind(r.chat_id)
    .bind(r.sender_chat_id)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(id) = blocked {
        return Ok(Reservation::Busy(id));
    }
    let batch_id: i64 = sqlx::query_scalar(
        "insert into manual_moderation_batches(chat_id,actor_user_id,source_message_id,command,status) values($1,$2,$3,$4,'completed') returning id",
    )
    .bind(r.chat_id)
    .bind(r.actor_user_id)
    .bind(r.command_message_id)
    .bind(r.action.as_str())
    .fetch_one(&mut *tx)
    .await?;
    let id: i64 = sqlx::query_scalar(
        "insert into manual_moderation_actions(batch_id,chat_id,target_user_id,target_kind,actor_user_id,action,reason,status) values($1,$2,$3,'sender_chat',$4,$5,$6,'processing') returning id",
    )
    .bind(batch_id)
    .bind(r.chat_id)
    .bind(r.sender_chat_id)
    .bind(r.actor_user_id)
    .bind(r.action.as_str())
    .bind(r.reason)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        "insert into manual_moderation_operations(batch_id,action_id,chat_id,target_user_id,target_kind,actor_user_id,operation_kind,status) values($1,$2,$3,$4,'sender_chat',$5,'apply','processing')",
    )
    .bind(batch_id)
    .bind(id)
    .bind(r.chat_id)
    .bind(r.sender_chat_id)
    .bind(r.actor_user_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "insert into manual_moderation_events(batch_id,action_id,chat_id,target_user_id,target_kind,actor_user_id,event,reason) values($1,$2,$3,$4,'sender_chat',$5,'requested',$6)",
    )
    .bind(batch_id)
    .bind(id)
    .bind(r.chat_id)
    .bind(r.sender_chat_id)
    .bind(r.actor_user_id)
    .bind(r.reason)
    .execute(&mut *tx)
    .await?;
    // Сохраняем ДО внешнего эффекта: crash/timeout не даёт разрешения на повтор.
    tx.commit().await?;
    Ok(Reservation::Started(id))
}

/// Фаза 3: общий unique-индекс one_applied_restriction требует, чтобы у
/// sender-цели была максимум одна applied-ban строка: новый applied ban
/// суперседит предыдущий, applied unban переводит предыдущий ban в
/// `revoked` (см. план в TELOXIDE_MODERATION_CANDIDATES.md).
async fn supersede_prior_applied_ban(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    current_action_id: i64,
    chat_id: i64,
    target_user_id: i64,
) -> anyhow::Result<()> {
    let current: Option<(String,)> =
        sqlx::query_as("select action from manual_moderation_actions where id = $1")
            .bind(current_action_id)
            .fetch_optional(&mut **tx)
            .await?;
    let Some((current_action,)) = current else {
        return Ok(());
    };
    let prior_status = if current_action == "unban" {
        "revoked"
    } else {
        "superseded"
    };
    let prior_id: Option<i64> = sqlx::query_scalar(
        "select id from manual_moderation_actions where chat_id = $1 and target_kind = 'sender_chat' and target_user_id = $2 and status = 'applied' and action = 'ban' and id <> $3 order by id desc limit 1",
    )
    .bind(chat_id)
    .bind(target_user_id)
    .bind(current_action_id)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(prior_id) = prior_id {
        sqlx::query(
            "update manual_moderation_actions set status = $2 where id = $1 and status = 'applied'",
        )
        .bind(prior_id)
        .bind(prior_status)
        .execute(&mut **tx)
        .await?;
        sqlx::query("update manual_moderation_actions set supersedes_action_id = $2 where id = $1")
            .bind(current_action_id)
            .bind(prior_id)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

pub async fn finish(pool: &PgPool, id: i64, acknowledged: bool) -> anyhow::Result<()> {
    let mut tx = pool.begin().await?;
    let row: Option<(i64, i64, i64, Option<String>)> = sqlx::query_as(
        "select chat_id, target_user_id, actor_user_id, reason from manual_moderation_actions where id=$1 and target_kind='sender_chat' and status='processing' for update",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((chat_id, target_user_id, actor_user_id, reason)) = row else {
        anyhow::bail!("channel operation completion lost ownership");
    };
    let (action_status, operation_status, event) = if acknowledged {
        ("applied", "succeeded", "applied")
    } else {
        ("unknown", "unknown", "unknown")
    };
    if acknowledged {
        supersede_prior_applied_ban(&mut tx, id, chat_id, target_user_id).await?;
    }
    let op_rows = sqlx::query(
        "update manual_moderation_operations set status=$2, lease_expires_at=null, updated_at=now() where action_id=$1 and target_kind='sender_chat' and status='processing'",
    )
    .bind(id)
    .bind(operation_status)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    anyhow::ensure!(op_rows == 1, "channel operation completion lost ownership");
    let action_rows = sqlx::query(
        "update manual_moderation_actions set status=$2, processing_lease_expires_at=null where id=$1 and target_kind='sender_chat' and status='processing'",
    )
    .bind(id)
    .bind(action_status)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    anyhow::ensure!(
        action_rows == 1,
        "channel operation completion lost ownership"
    );
    let batch_id: i64 =
        sqlx::query_scalar("select batch_id from manual_moderation_actions where id = $1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    sqlx::query(
        "insert into manual_moderation_events(batch_id,action_id,chat_id,target_user_id,target_kind,actor_user_id,event,reason) values($1,$2,$3,$4,'sender_chat',$5,$6,$7)",
    )
    .bind(batch_id)
    .bind(id)
    .bind(chat_id)
    .bind(target_user_id)
    .bind(actor_user_id)
    .bind(event)
    .bind(reason)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Не позволяет edited update переключить уже зарегистрированную цель на user path.
pub async fn command_exists(pool: &PgPool, chat: i64, message: i32) -> anyhow::Result<bool> {
    Ok(sqlx::query_scalar("select exists(select 1 from manual_moderation_batches b join manual_moderation_actions a on a.batch_id = b.id and a.target_kind = 'sender_chat' where b.chat_id=$1 and b.source_message_id=$2)").bind(chat).bind(message).fetch_one(pool).await?)
}

#[derive(Debug, sqlx::FromRow)]
pub struct PendingOperation {
    pub id: i64,
    pub sender_chat_id: i64,
    pub command_message_id: i32,
    pub actor_user_id: i64,
    pub action: String,
    pub reason: Option<String>,
    pub status: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug)]
pub struct PendingPage {
    pub operations: Vec<PendingOperation>,
    pub total: i64,
    pub page: u32,
}

/// Операции, которые блокируют новые команды этого канала. Выдача ограничена
/// одной страницей, чтобы `/channelops` не превышал лимит Telegram.
pub async fn pending(pool: &PgPool, chat_id: i64, page: u32) -> anyhow::Result<PendingPage> {
    anyhow::ensure!(page > 0, "invalid channel operations page");
    let total: i64 = sqlx::query_scalar(
        "select count(*) from manual_moderation_actions
         where chat_id = $1 and target_kind = 'sender_chat' and status in ('processing', 'unknown')",
    )
    .bind(chat_id)
    .fetch_one(pool)
    .await?;
    let offset = i64::from(page - 1) * PENDING_PAGE_SIZE;
    let operations = sqlx::query_as::<_, PendingOperation>(
        r#"select a.id, a.target_user_id as sender_chat_id,
                  b.source_message_id as command_message_id,
                  a.actor_user_id, a.action, a.reason,
                  case a.status when 'processing' then 'started' else a.status end as status,
                  a.created_at
           from manual_moderation_actions a
           join manual_moderation_batches b on b.id = a.batch_id
           where a.chat_id = $1 and a.target_kind = 'sender_chat'
             and a.status in ('processing', 'unknown')
           order by a.id
           limit $2 offset $3"#,
    )
    .bind(chat_id)
    .bind(PENDING_PAGE_SIZE)
    .bind(offset)
    .fetch_all(pool)
    .await?;
    Ok(PendingPage {
        operations,
        total,
        page,
    })
}

#[derive(Debug, PartialEq, Eq)]
pub enum ReconcileOutcome {
    Resolved {
        previous_status: String,
        sender_chat_id: i64,
        action: String,
    },
    NotFound,
    AlreadyResolved {
        status: String,
    },
    TooRecent {
        retry_after_seconds: i64,
    },
}

/// Фиксирует проверенный администратором исход. Telegram не вызывается:
/// решение принимает человек, бот только снимает блокировку журнала.
pub async fn reconcile(
    pool: &PgPool,
    chat_id: i64,
    operation_id: i64,
    actor_user_id: i64,
    resolution: Resolution,
    note: Option<&str>,
) -> anyhow::Result<ReconcileOutcome> {
    anyhow::ensure!(
        operation_id > 0 && actor_user_id > 0,
        "invalid reconciliation request"
    );
    let mut tx = pool.begin().await?;
    let Some((sender_chat_id,)): Option<(i64,)> = sqlx::query_as(
        "select target_user_id from manual_moderation_actions where id=$1 and chat_id=$2 and target_kind='sender_chat'",
    )
    .bind(operation_id)
    .bind(chat_id)
    .fetch_optional(&mut *tx)
    .await?
    else {
        tx.rollback().await?;
        return Ok(ReconcileOutcome::NotFound);
    };
    // Тот же per-target lock, что и в reserve: новая команда канала не
    // проскочит между проверкой и фиксацией подтверждения.
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("manual-sender-chat:{chat_id}:{sender_chat_id}"))
        .execute(&mut *tx)
        .await?;
    let row: Option<(i64, String, String, DateTime<Utc>)> = sqlx::query_as(
        r#"select target_user_id, action, status, created_at
           from manual_moderation_actions
           where id = $1 and chat_id = $2 and target_kind = 'sender_chat'
           for update"#,
    )
    .bind(operation_id)
    .bind(chat_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((sender_chat_id, action, status, created_at)) = row else {
        tx.rollback().await?;
        return Ok(ReconcileOutcome::NotFound);
    };
    fn legacy_status(status: &str) -> &'static str {
        match status {
            "processing" => "started",
            "applied" => "succeeded",
            "failed" => "failed",
            "revoked" => "revoked",
            "superseded" => "superseded",
            "pending" => "pending",
            _ => "unknown",
        }
    }
    if !matches!(status.as_str(), "processing" | "unknown") {
        tx.rollback().await?;
        return Ok(ReconcileOutcome::AlreadyResolved {
            status: legacy_status(&status).to_string(),
        });
    }
    if status == "processing" {
        let age = Utc::now()
            .signed_duration_since(created_at)
            .num_seconds()
            .max(0);
        if age < STARTED_RECONCILE_GRACE_SECONDS {
            tx.rollback().await?;
            return Ok(ReconcileOutcome::TooRecent {
                retry_after_seconds: STARTED_RECONCILE_GRACE_SECONDS - age,
            });
        }
    }
    let (new_action_status, new_operation_status) = match resolution {
        Resolution::Applied => ("applied", "succeeded"),
        Resolution::NotApplied => ("failed", "failed"),
    };
    let changed = sqlx::query(
        r#"update manual_moderation_operations
           set status = $3, updated_at = now(), lease_expires_at = null,
               reconciled_at = now(), reconciled_by = $4, resolution = $5,
               reconciliation_note = $6
           where action_id = $1 and target_kind = 'sender_chat'
             and status in ('processing', 'unknown')"#,
    )
    .bind(operation_id)
    .bind(chat_id)
    .bind(new_operation_status)
    .bind(actor_user_id)
    .bind(resolution.as_str())
    .bind(note)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    anyhow::ensure!(changed == 1, "channel reconciliation lost ownership");
    if resolution == Resolution::Applied {
        supersede_prior_applied_ban(&mut tx, operation_id, chat_id, sender_chat_id).await?;
    }
    let changed = sqlx::query(
        r#"update manual_moderation_actions
           set status = $3, processing_lease_expires_at = null
           where id = $1 and chat_id = $2 and target_kind = 'sender_chat' and status = $4"#,
    )
    .bind(operation_id)
    .bind(chat_id)
    .bind(new_action_status)
    .bind(&status)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    anyhow::ensure!(changed == 1, "channel reconciliation lost ownership");
    let batch_id: i64 =
        sqlx::query_scalar("select batch_id from manual_moderation_actions where id = $1")
            .bind(operation_id)
            .fetch_one(&mut *tx)
            .await?;
    sqlx::query(
        "insert into manual_moderation_events(batch_id,action_id,chat_id,target_user_id,target_kind,actor_user_id,event,reason) values($1,$2,$3,$4,'sender_chat',$5,$6,$7)",
    )
    .bind(batch_id)
    .bind(operation_id)
    .bind(chat_id)
    .bind(sender_chat_id)
    .bind(actor_user_id)
    .bind(new_action_status)
    .bind(note)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(ReconcileOutcome::Resolved {
        previous_status: legacy_status(&status).to_string(),
        sender_chat_id,
        action,
    })
}

// Общий lock для двух журналов не позволяет edited command сменить тип цели в гонке.
pub(super) async fn lock_command(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    chat: i64,
    message: i32,
) -> anyhow::Result<()> {
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("manual-command:{chat}:{message}"))
        .execute(&mut **tx)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolution_parser_accepts_only_explicit_states() {
        assert_eq!(Resolution::parse("applied").unwrap(), Resolution::Applied);
        assert_eq!(
            Resolution::parse("not_applied").unwrap(),
            Resolution::NotApplied
        );
        assert!(Resolution::parse("maybe").is_err());
        assert!(Resolution::parse("").is_err());
    }

    #[test]
    fn started_operations_have_a_reconciliation_grace_period() {
        const {
            assert!(STARTED_RECONCILE_GRACE_SECONDS > 15);
        }
    }
}
