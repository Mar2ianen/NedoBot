use teloxide::prelude::*;

use crate::features::stats::report::{
    send_bottom_messages, send_chat_stats, send_top_messages, send_top_reacted, send_top_word,
    send_user_stats,
};
use crate::features::stats::strings::StatsStrings;
use crate::features::stats::types::{StatsPeriod, StatsRender};
use crate::state::AppState;
use crate::telegram::commands::Command;

use super::CommandContext;

pub(super) async fn dispatch(
    bot: &teloxide::adaptors::DefaultParseMode<Bot>,
    msg: &Message,
    state: &AppState,
    command: Command,
) -> ResponseResult<()> {
    let raw_args = match &command {
        Command::Status(args)
        | Command::TopWord(args)
        | Command::UserStats(args)
        | Command::UserStatus(args)
        | Command::Me(args) => super::super::raw_message_args(msg).unwrap_or(args),
        Command::StatsDay(args)
        | Command::StatsWeek(args)
        | Command::StatsMonth(args)
        | Command::TopMsg(args)
        | Command::TopReact(args)
        | Command::BottomMsg(args) => args,
        _ => unreachable!("only stats commands are routed here"),
    }
    .to_owned();
    let raw_args = raw_args.as_str();
    let context = CommandContext::new(bot, msg, state, raw_args);
    let pool = &context.state.pool;
    let strings = StatsStrings::for_locale(&context.state.config.stats_locale);

    match command {
        Command::StatsDay(args) => {
            send_chat_stats(
                context.bot,
                context.scope.output_chat,
                pool,
                context.scope.stats_chat_id,
                &context.state.render_time,
                StatsPeriod::Day,
                super::super::render_from_message_or_args(context.message, &args),
                &strings,
                context.audience.0,
            )
            .await?;
        }
        Command::StatsWeek(args) => {
            send_chat_stats(
                context.bot,
                context.scope.output_chat,
                pool,
                context.scope.stats_chat_id,
                &context.state.render_time,
                StatsPeriod::Week,
                super::super::render_from_message_or_args(context.message, &args),
                &strings,
                context.audience.0,
            )
            .await?;
        }
        Command::StatsMonth(args) => {
            send_chat_stats(
                context.bot,
                context.scope.output_chat,
                pool,
                context.scope.stats_chat_id,
                &context.state.render_time,
                StatsPeriod::Month,
                super::super::render_from_message_or_args(context.message, &args),
                &strings,
                context.audience.0,
            )
            .await?;
        }
        Command::Status(args) => {
            let period =
                super::super::status_period_from_args(raw_args).unwrap_or(StatsPeriod::Day);
            send_chat_stats(
                context.bot,
                context.scope.output_chat,
                pool,
                context.scope.stats_chat_id,
                &state.render_time,
                period,
                super::super::render_from_message_or_args(context.message, &args),
                &strings,
                context.audience.0,
            )
            .await?;
        }
        Command::TopMsg(args) => {
            send_top_messages(
                context.bot,
                context.scope.output_chat,
                pool,
                context.scope.stats_chat_id,
                super::super::render_from_message_or_args(msg, &args),
                &strings,
                context.audience.0,
            )
            .await?;
        }
        Command::TopWord(_args) => {
            let Some(parsed) = super::super::parse_top_word_args(raw_args) else {
                super::super::send_command_reply_html_for_args(
                    context.bot,
                    context.message,
                    context.state,
                    raw_args,
                    "Использование: /topword <слово> [-r|-p] [-e]. Ищет отдельные вхождения без учета регистра.",
                )
                .await?;
                return Ok(());
            };
            send_top_word(
                context.bot,
                context.scope.output_chat,
                pool,
                context.scope.stats_chat_id,
                &parsed.word,
                parsed.render,
                &strings,
                context.audience.0,
            )
            .await?;
        }
        Command::TopReact(args) => {
            send_top_reacted(
                context.bot,
                context.scope.output_chat,
                pool,
                context.scope.stats_chat_id,
                super::super::render_from_message_or_args(context.message, &args),
                &strings,
                context.audience.0,
            )
            .await?;
        }
        Command::BottomMsg(args) => {
            send_bottom_messages(
                context.bot,
                context.scope.output_chat,
                pool,
                context.scope.stats_chat_id,
                super::super::render_from_message_or_args(context.message, &args),
                &strings,
                context.audience.0,
            )
            .await?;
        }
        Command::UserStats(_target) | Command::UserStatus(_target) => {
            let (target, fallback_user_id, render) = resolve_user_stats_target(
                raw_args,
                context.actor.reply_user_id,
                context.actor.sender_user_id,
                false,
            );
            send_user_stats(
                context.bot,
                context.scope.output_chat,
                pool,
                &context.state.config,
                context.scope.stats_chat_id,
                target.as_deref(),
                fallback_user_id,
                render,
                &strings,
                &context.state.render_time,
                context.audience.0,
            )
            .await?;
        }
        Command::Me(_target) => {
            let (target, fallback_user_id, render) = resolve_user_stats_target(
                raw_args,
                context.actor.reply_user_id,
                context.actor.sender_user_id,
                true,
            );
            send_user_stats(
                context.bot,
                context.scope.output_chat,
                pool,
                &context.state.config,
                context.scope.stats_chat_id,
                target.as_deref(),
                fallback_user_id,
                render,
                &strings,
                &context.state.render_time,
                context.audience.0,
            )
            .await?;
        }
        _ => unreachable!("only stats commands are routed here"),
    }
    Ok(())
}

/// Resolve explicit target, fallback user and render for the `/userstats`
/// family. `force_self` (`/me`) ignores the reply author: without an explicit
/// target the command always describes its sender.
fn resolve_user_stats_target(
    raw_args: &str,
    reply_user_id: Option<i64>,
    sender_user_id: Option<i64>,
    force_self: bool,
) -> (Option<String>, Option<i64>, StatsRender) {
    let args = super::super::parse_user_stats_args(raw_args);
    let fallback_user_id = if force_self {
        sender_user_id
    } else {
        reply_user_id.or(sender_user_id)
    };
    (args.target, fallback_user_id, args.render)
}

#[cfg(test)]
mod tests {
    use super::resolve_user_stats_target;
    use crate::features::stats::types::StatsRender;

    #[test]
    fn me_without_target_ignores_reply_author() {
        let (target, fallback, render) = resolve_user_stats_target("", Some(111), Some(222), true);
        assert_eq!(target, None);
        assert_eq!(fallback, Some(222));
        assert_eq!(render, StatsRender::Rich);
    }

    #[test]
    fn userstats_without_target_uses_reply_author() {
        let (target, fallback, _) = resolve_user_stats_target("", Some(111), Some(222), false);
        assert_eq!(target, None);
        assert_eq!(fallback, Some(111));
    }

    #[test]
    fn me_with_explicit_target_keeps_target_and_flags() {
        let (target, fallback, render) =
            resolve_user_stats_target("333 -p", Some(111), Some(222), true);
        assert_eq!(target.as_deref(), Some("333"));
        assert_eq!(fallback, Some(222));
        assert_eq!(render, StatsRender::Html);
    }

    #[test]
    fn me_with_only_flags_uses_sender() {
        let (target, fallback, render) = resolve_user_stats_target("-p -e", None, Some(222), true);
        assert_eq!(target, None);
        assert_eq!(fallback, Some(222));
        assert_eq!(render, StatsRender::Html);
    }
}
