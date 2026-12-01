//! Bounded file delivery for public-chat media messages.

use std::{
    env, io,
    pin::Pin,
    sync::LazyLock,
    task::{Context, Poll},
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use rmcp::{
    ErrorData,
    model::{CallToolResult, ContentBlock, ResourceContents},
    schemars::{self, JsonSchema},
};
use serde::{Deserialize, Serialize};
use teloxide::{Bot, net::Download, prelude::Requester, types::FileId};
use tokio::{io::AsyncWrite, sync::Semaphore};

use crate::features::chat_read_api::{
    ChatReadApi,
    types::{ChatMediaAttachment, MAX_CHAT_MEDIA_PAGE_SIZE},
};

use super::{invalid_arguments, read_error};

pub const ENABLED_ENV: &str = "MCP_MEDIA_ENABLED";
pub const TELEGRAM_BOT_TOKEN_ENV: &str = "MCP_TELEGRAM_BOT_TOKEN";

const MAX_MEDIA_BYTES: u64 = 5 * 1024 * 1024;
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
pub const MAX_MEDIA_PAGE_ATTACHMENTS: usize = MAX_CHAT_MEDIA_PAGE_SIZE;
pub const MAX_MEDIA_PAGE_RAW_BYTES: u64 = MAX_MEDIA_BYTES * MAX_MEDIA_PAGE_ATTACHMENTS as u64;
const DEFAULT_MEDIA_PAGE_ATTACHMENTS: usize = 2;
const MEDIA_REQUEST_TIMEOUT: Duration = Duration::from_secs(90);
pub(crate) const MAX_CONCURRENT_MEDIA_REQUESTS: usize = 2;
static MEDIA_REQUEST_SLOTS: LazyLock<Semaphore> =
    LazyLock::new(|| Semaphore::new(MAX_CONCURRENT_MEDIA_REQUESTS));

#[derive(Clone)]
pub struct TelegramMediaConfig {
    bot: Bot,
}

impl TelegramMediaConfig {
    pub(crate) fn from_bot(bot: Bot) -> Self {
        Self { bot }
    }

    pub fn from_env() -> anyhow::Result<Option<Self>> {
        let enabled = env::var_os(ENABLED_ENV)
            .map(|value| {
                value
                    .into_string()
                    .map_err(|_| anyhow::anyhow!("{ENABLED_ENV} must be a valid Unicode boolean"))
            })
            .transpose()?
            .unwrap_or_else(|| "false".to_owned());
        let enabled = match enabled.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => true,
            "false" | "0" | "no" => false,
            _ => anyhow::bail!("{ENABLED_ENV} must be a boolean"),
        };
        if !enabled {
            return Ok(None);
        }

        let token = env::var(TELEGRAM_BOT_TOKEN_ENV).map_err(|_| {
            anyhow::anyhow!("{TELEGRAM_BOT_TOKEN_ENV} is required when media is enabled")
        })?;
        let valid_token = token.split_once(':').is_some_and(|(bot_id, secret)| {
            !bot_id.is_empty()
                && bot_id.bytes().all(|byte| byte.is_ascii_digit())
                && !secret.is_empty()
                && secret.len() <= 256
                && secret
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        });
        anyhow::ensure!(
            valid_token,
            "{TELEGRAM_BOT_TOKEN_ENV} has an invalid format"
        );

        Ok(Some(Self::from_bot(Bot::new(token))))
    }

    async fn download(
        &self,
        file_id: &str,
        declared_size: Option<i64>,
    ) -> Result<Vec<u8>, DownloadError> {
        self.download_with_timeout(file_id, declared_size, HTTP_TIMEOUT)
            .await
    }

    async fn download_with_timeout(
        &self,
        file_id: &str,
        declared_size: Option<i64>,
        timeout: Duration,
    ) -> Result<Vec<u8>, DownloadError> {
        if declared_size.is_some_and(|size| size < 0 || size > MAX_MEDIA_BYTES as i64) {
            return Err(DownloadError::TooLarge(
                declared_size.unwrap_or_default() as u64
            ));
        }
        tokio::time::timeout(timeout, self.download_bounded(file_id))
            .await
            .map_err(|_| DownloadError::Provider)?
    }

    async fn download_bounded(&self, file_id: &str) -> Result<Vec<u8>, DownloadError> {
        let file = self
            .bot
            .get_file(FileId(file_id.to_owned()))
            .await
            .map_err(|_| DownloadError::Provider)?;
        if file.size as u64 > MAX_MEDIA_BYTES {
            return Err(DownloadError::TooLarge(file.size as u64));
        }

        let mut writer = BoundedMediaWriter::new(MAX_MEDIA_BYTES as usize);
        if self
            .bot
            .download_file(&file.path, &mut writer)
            .await
            .is_err()
        {
            if let Some(size) = writer.exceeded_at {
                return Err(DownloadError::TooLarge(size as u64));
            }
            return Err(DownloadError::Provider);
        }
        Ok(writer.bytes)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetMediaInput {
    /// ID of a public-chat message containing supported media.
    pub message_id: i32,
    /// Zero-based attachment offset returned as `next_offset` for the next page.
    #[serde(default)]
    pub offset: u32,
    /// Attachments in this response (1-4); defaults to 2.
    #[serde(default = "default_media_page_limit")]
    #[schemars(range(min = 1, max = 4))]
    pub limit: usize,
}

fn default_media_page_limit() -> usize {
    DEFAULT_MEDIA_PAGE_ATTACHMENTS
}

#[derive(Debug)]
enum DownloadError {
    TooLarge(u64),
    Provider,
}

pub async fn get_media(
    api: &ChatReadApi,
    config: Option<&TelegramMediaConfig>,
    input: GetMediaInput,
) -> Result<CallToolResult, ErrorData> {
    if input.message_id <= 0 {
        return Err(invalid_arguments("message_id must be positive"));
    }
    if !(1..=MAX_MEDIA_PAGE_ATTACHMENTS).contains(&input.limit) {
        return Err(invalid_arguments("limit must be between 1 and 4"));
    }
    let Some(config) = config else {
        return Ok(tool_error("Раздача файлов через MCP выключена."));
    };

    match tokio::time::timeout(MEDIA_REQUEST_TIMEOUT, async {
        let _slot = MEDIA_REQUEST_SLOTS
            .acquire()
            .await
            .map_err(|_| read_error("media retrieval is unavailable"))?;
        get_media_page(api, config, input).await
    })
    .await
    {
        Ok(result) => result,
        Err(_) => Ok(tool_error(
            "Загрузка страницы вложений превысила лимит 90 секунд. Повторите запрос с тем же offset или меньшим limit.",
        )),
    }
}

async fn get_media_page(
    api: &ChatReadApi,
    config: &TelegramMediaConfig,
    input: GetMediaInput,
) -> Result<CallToolResult, ErrorData> {
    let page = api
        .message_media_page(
            input.message_id,
            i64::from(input.offset),
            input.limit as i64,
        )
        .await
        .map_err(|_| read_error("media metadata lookup failed"))?;
    if page.total_count == 0 {
        return Ok(tool_error(
            "В сообщении нет доступного вложения поддерживаемого типа.",
        ));
    }

    let attachments = page
        .attachments
        .into_iter()
        .take(input.limit)
        .collect::<Vec<_>>();
    let returned = attachments.len();
    let next_offset = u64::from(input.offset).saturating_add(returned as u64);
    // A concurrent delete can make OFFSET return an empty page while the
    // separately counted total is stale. Treat that as terminal so clients
    // cannot get stuck retrying a cursor that makes no progress.
    let has_more = returned > 0 && next_offset < page.total_count as u64;
    let next_offset_text = if has_more {
        next_offset.to_string()
    } else {
        "null".to_owned()
    };
    let mut content = vec![ContentBlock::text(format!(
        "Вложения: offset={}, returned={}, total={}, has_more={}, next_offset={}",
        input.offset, returned, page.total_count, has_more, next_offset_text
    ))];
    content.extend(retrieve_attachments(config, attachments).await);
    if content
        .iter()
        .all(|block| matches!(block, ContentBlock::Text(_)))
    {
        return Ok(CallToolResult::error(content));
    }
    Ok(CallToolResult::success(content))
}

async fn retrieve_attachments(
    config: &TelegramMediaConfig,
    attachments: Vec<ChatMediaAttachment>,
) -> Vec<ContentBlock> {
    let attachments = attachments.into_iter().take(MAX_MEDIA_PAGE_ATTACHMENTS);
    let mut content = Vec::with_capacity(MAX_MEDIA_PAGE_ATTACHMENTS * 2);
    for attachment in attachments {
        append_attachment(&mut content, config, attachment).await;
    }
    content
}

async fn append_attachment(
    content: &mut Vec<ContentBlock>,
    config: &TelegramMediaConfig,
    attachment: ChatMediaAttachment,
) {
    let display_name = attachment_name(&attachment);
    match config
        .download(&attachment.file_id, attachment.file_size)
        .await
    {
        Ok(bytes) => match attachment.media_kind.as_str() {
            kind if is_photo_kind(kind) => {
                content.push(ContentBlock::text(format!(
                    "Фото из сообщения {} ({} байт)",
                    attachment.message_id,
                    bytes.len()
                )));
                content.push(ContentBlock::image(BASE64.encode(bytes), "image/jpeg"));
            }
            _ => {
                let uri = format!(
                    "nedonews://telegram-media/{}/{}",
                    attachment.message_id, attachment.media_kind
                );
                content.push(ContentBlock::text(format!(
                    "Файл {display_name} из сообщения {} ({} байт)",
                    attachment.message_id,
                    bytes.len()
                )));
                content.push(ContentBlock::resource(
                    ResourceContents::blob(BASE64.encode(bytes), uri)
                        .with_mime_type(resource_mime_type(&attachment)),
                ));
            }
        },
        Err(DownloadError::TooLarge(size)) => {
            content.push(ContentBlock::text(format!(
                "Файл {display_name} пропущен: размер {size} байт превышает лимит {MAX_MEDIA_BYTES} байт."
            )));
        }
        Err(DownloadError::Provider) => {
            content.push(ContentBlock::text(format!(
                "Не удалось получить {display_name} из Telegram."
            )));
        }
    }
}

fn attachment_name(attachment: &ChatMediaAttachment) -> String {
    if is_photo_kind(&attachment.media_kind) {
        return format!("message-{}.jpg", attachment.message_id);
    }
    let media_kind = [
        "video_note",
        "live_photo",
        "animation",
        "document",
        "audio",
        "voice",
        "sticker",
        "video",
    ]
    .into_iter()
    .find(|kind| attachment.media_kind.ends_with(kind))
    .unwrap_or(attachment.media_kind.as_str());
    let fallback = match media_kind {
        "video" | "video_note" | "animation" | "live_photo" => "telegram-video.mp4",
        "audio" => "telegram-audio.mp3",
        "voice" => "telegram-voice.ogg",
        "sticker" => match attachment.mime_type.as_deref() {
            Some("application/x-tgsticker") => "telegram-sticker.tgs",
            Some("video/webm") => "telegram-sticker.webm",
            _ => "telegram-sticker.webp",
        },
        _ => "document.bin",
    };
    let name = attachment
        .file_name
        .as_deref()
        .unwrap_or(fallback)
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(fallback)
        .chars()
        .filter(|character| !character.is_control())
        .take(120)
        .collect::<String>();
    if name.trim().is_empty() {
        fallback.to_owned()
    } else {
        name
    }
}

fn resource_mime_type(attachment: &ChatMediaAttachment) -> String {
    if is_photo_kind(&attachment.media_kind) {
        return "image/jpeg".to_owned();
    }
    if let Some(mime_type) = attachment
        .mime_type
        .as_deref()
        .and_then(normalize_mime_type)
    {
        return mime_type;
    }
    match attachment.media_kind.as_str() {
        "video" | "video_note" | "animation" | "live_photo" => "video/mp4",
        "audio" => "audio/mpeg",
        "voice" => "audio/ogg",
        "sticker" => "image/webp",
        _ => "application/octet-stream",
    }
    .to_owned()
}

fn is_photo_kind(media_kind: &str) -> bool {
    matches!(media_kind, "photo" | "live_photo_photo" | "poll_photo")
        || (media_kind.ends_with("_photo")
            && media_kind != "live_photo"
            && !media_kind.ends_with("_live_photo"))
}

fn normalize_mime_type(value: &str) -> Option<String> {
    if value.len() > 127 || !value.is_ascii() {
        return None;
    }
    let (kind, subtype) = value.split_once('/')?;
    let token = |part: &str| {
        !part.is_empty()
            && part.bytes().all(|byte| {
                byte.is_ascii_alphanumeric()
                    || matches!(
                        byte,
                        b'!' | b'#' | b'$' | b'&' | b'^' | b'_' | b'.' | b'+' | b'-'
                    )
            })
    };
    (token(kind) && token(subtype) && !subtype.contains('/')).then(|| value.to_ascii_lowercase())
}

struct BoundedMediaWriter {
    bytes: Vec<u8>,
    max_bytes: usize,
    exceeded_at: Option<usize>,
}

impl BoundedMediaWriter {
    fn new(max_bytes: usize) -> Self {
        Self {
            bytes: Vec::new(),
            max_bytes,
            exceeded_at: None,
        }
    }
}

impl AsyncWrite for BoundedMediaWriter {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _context: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        let Some(next_size) = self.bytes.len().checked_add(buffer.len()) else {
            self.exceeded_at = Some(usize::MAX);
            return Poll::Ready(Err(io::Error::other("media exceeds configured size limit")));
        };
        if next_size > self.max_bytes {
            self.exceeded_at = Some(next_size);
            return Poll::Ready(Err(io::Error::other("media exceeds configured size limit")));
        }
        self.bytes.extend_from_slice(buffer);
        Poll::Ready(Ok(buffer.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

fn tool_error(message: impl Into<String>) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(message)])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn declared_oversize_is_rejected_before_calling_telegram() {
        let config = TelegramMediaConfig {
            bot: Bot::new("123:test"),
        };

        let error = config
            .download("file-id", Some((MAX_MEDIA_BYTES + 1) as i64))
            .await
            .expect_err("declared oversize must be rejected before network access");

        assert!(matches!(error, DownloadError::TooLarge(size) if size == MAX_MEDIA_BYTES + 1));
        let error = config
            .download("file-id", Some(-1))
            .await
            .expect_err("negative file sizes must be rejected");
        assert!(matches!(error, DownloadError::TooLarge(_)));
    }

    #[tokio::test]
    async fn provider_reported_oversize_is_rejected_before_file_download() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0_u8; 2048];
            let _ = stream.read(&mut request).unwrap();
            let response = format!(
                "{{\"ok\":true,\"result\":{{\"file_id\":\"file-id\",\"file_unique_id\":\"unique-id\",\"file_size\":{},\"file_path\":\"should-not-download.bin\"}}}}",
                MAX_MEDIA_BYTES + 1
            );
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                response.len(),
                response
            )
            .unwrap();
        });
        let bot = Bot::new("123:test").set_api_url(format!("http://{address}/").parse().unwrap());
        let config = TelegramMediaConfig { bot };

        let error = config
            .download_bounded("file-id")
            .await
            .expect_err("provider-reported oversize must be rejected");

        assert!(matches!(error, DownloadError::TooLarge(size) if size == MAX_MEDIA_BYTES + 1));
        server.join().unwrap();
    }

    #[tokio::test]
    async fn declared_and_provider_reported_boundary_limits_are_downloadable() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for file_size in [MAX_MEDIA_BYTES - 1, MAX_MEDIA_BYTES] {
                for request_index in 0..2 {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut request = [0_u8; 2048];
                    let _ = stream.read(&mut request).unwrap();
                    if request_index == 0 {
                        let response = format!(
                            "{{\"ok\":true,\"result\":{{\"file_id\":\"file-id\",\"file_unique_id\":\"unique-id\",\"file_size\":{},\"file_path\":\"file.bin\"}}}}",
                            file_size
                        );
                        write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            response.len(),
                            response
                        )
                        .unwrap();
                    } else {
                        let bytes = vec![b'x'; file_size as usize];
                        write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            bytes.len()
                        )
                        .unwrap();
                        stream.write_all(&bytes).unwrap();
                    }
                }
            }
        });
        let bot = Bot::new("123:test").set_api_url(format!("http://{address}/").parse().unwrap());
        let config = TelegramMediaConfig { bot };

        for file_size in [MAX_MEDIA_BYTES - 1, MAX_MEDIA_BYTES] {
            let bytes = config
                .download("file-id", Some(file_size as i64))
                .await
                .expect("declared and provider-reported boundary limits must remain accepted");
            assert_eq!(bytes.len(), file_size as usize);
        }
        server.join().unwrap();
    }

    #[tokio::test]
    async fn provider_timeout_is_reported_without_returning_partial_media() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let Ok(Ok((mut stream, _))) =
                tokio::time::timeout(Duration::from_secs(5), listener.accept()).await
            else {
                return false;
            };
            let mut request = [0_u8; 2048];
            let _ = stream.read(&mut request).await;
            tokio::time::sleep(Duration::from_secs(1)).await;
            let response = r#"{"ok":true,"result":{"file_id":"file-id","file_unique_id":"unique-id","file_size":4,"file_path":"file.bin"}}"#;
            let _ = stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        response.len(),
                        response
                    )
                    .as_bytes(),
                )
                .await;
            true
        });
        let bot = Bot::new("123:test").set_api_url(format!("http://{address}/").parse().unwrap());
        let config = TelegramMediaConfig { bot };

        let result = config
            .download_with_timeout("file-id", Some(4), Duration::from_millis(500))
            .await;

        assert!(
            server.await.unwrap(),
            "mock Telegram API must receive the request"
        );
        assert!(
            matches!(result, Err(DownloadError::Provider)),
            "slow Telegram file API must time out without returning media"
        );
    }

    #[tokio::test]
    async fn zero_byte_file_is_not_rejected_as_a_negative_size() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for response in [
                r#"{"ok":true,"result":{"file_id":"empty-file","file_unique_id":"empty-unique","file_size":0,"file_path":"empty.bin"}}"#,
                "",
            ] {
                let Ok(Ok((mut stream, _))) =
                    tokio::time::timeout(Duration::from_secs(5), listener.accept()).await
                else {
                    return false;
                };
                let mut request = [0_u8; 2048];
                let _ = stream.read(&mut request).await;
                let (content_type, body) = if response.is_empty() {
                    ("application/octet-stream", "")
                } else {
                    ("application/json", response)
                };
                let wire = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                if stream.write_all(wire.as_bytes()).await.is_err() {
                    return false;
                }
            }
            true
        });
        let bot = Bot::new("123:test").set_api_url(format!("http://{address}/").parse().unwrap());
        let config = TelegramMediaConfig { bot };

        let result = config
            .download_with_timeout("empty-file", Some(0), Duration::from_secs(2))
            .await;

        assert!(
            server.await.unwrap(),
            "mock Telegram API must receive both requests"
        );
        assert!(
            result
                .expect("zero-byte file is a valid empty download")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn fake_telegram_api_retrieves_each_supported_media_kind() {
        let attachments = [
            ("photo", Some("image/jpeg")),
            ("video", Some("video/mp4")),
            ("document", Some("application/pdf")),
            ("audio", Some("audio/mpeg")),
            ("voice", Some("audio/ogg")),
            ("sticker", Some("image/webp")),
            ("animation", Some("video/mp4")),
            ("video_note", Some("video/mp4")),
            ("live_photo", Some("video/mp4")),
            ("live_photo_photo", Some("image/jpeg")),
            ("poll_photo", Some("image/jpeg")),
            ("poll_option_0_photo", Some("image/jpeg")),
            ("poll_option_1_video", Some("video/mp4")),
            ("poll_option_2_live_photo", Some("video/mp4")),
            ("poll_option_2_live_photo_photo", Some("image/jpeg")),
            ("poll_animation", Some("video/mp4")),
            ("poll_audio", Some("audio/mpeg")),
            ("poll_document", Some("application/pdf")),
            ("poll_sticker", Some("image/webp")),
            ("poll_live_photo", Some("video/mp4")),
            ("poll_live_photo_photo", Some("image/jpeg")),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, (media_kind, mime_type))| ChatMediaAttachment {
            message_id: index as i32 + 1,
            media_kind: media_kind.to_owned(),
            file_id: format!("file-{index}"),
            file_size: Some(4),
            file_name: None,
            mime_type: mime_type.map(str::to_owned),
        })
        .collect::<Vec<_>>();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let request_count = attachments.len();
        let server = std::thread::spawn(move || {
            for _ in 0..request_count {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0_u8; 2048];
                let _ = stream.read(&mut request).unwrap();
                let response = r#"{"ok":true,"result":{"file_id":"file","file_unique_id":"unique","file_size":4,"file_path":"media.bin"}}"#;
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    response.len(),
                    response
                )
                .unwrap();

                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0_u8; 2048];
                let _ = stream.read(&mut request).unwrap();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 4\r\nConnection: close\r\n\r\nDATA"
                )
                .unwrap();
            }
        });
        let config = TelegramMediaConfig {
            bot: Bot::new("123:test").set_api_url(format!("http://{address}/").parse().unwrap()),
        };

        let blocks = retrieve_attachments(&config, attachments).await;

        server.join().unwrap();
        assert_eq!(
            blocks.len(),
            42,
            "each attachment returns a label and payload"
        );
        for (index, (media_kind, expected_mime)) in [
            ("photo", "image/jpeg"),
            ("video", "video/mp4"),
            ("document", "application/pdf"),
            ("audio", "audio/mpeg"),
            ("voice", "audio/ogg"),
            ("sticker", "image/webp"),
            ("animation", "video/mp4"),
            ("video_note", "video/mp4"),
            ("live_photo", "video/mp4"),
            ("live_photo_photo", "image/jpeg"),
            ("poll_photo", "image/jpeg"),
            ("poll_option_0_photo", "image/jpeg"),
            ("poll_option_1_video", "video/mp4"),
            ("poll_option_2_live_photo", "video/mp4"),
            ("poll_option_2_live_photo_photo", "image/jpeg"),
            ("poll_animation", "video/mp4"),
            ("poll_audio", "audio/mpeg"),
            ("poll_document", "application/pdf"),
            ("poll_sticker", "image/webp"),
            ("poll_live_photo", "video/mp4"),
            ("poll_live_photo_photo", "image/jpeg"),
        ]
        .into_iter()
        .enumerate()
        {
            let payload = &blocks[index * 2 + 1];
            if is_photo_kind(media_kind) {
                assert!(matches!(payload, ContentBlock::Image(_)));
            } else {
                let ContentBlock::Resource(resource) = payload else {
                    panic!("{media_kind} must use an MCP resource block");
                };
                assert!(matches!(
                    &resource.resource,
                    ResourceContents::BlobResourceContents {
                        mime_type: Some(mime),
                        ..
                    } if mime == expected_mime
                ));
            }
        }
        assert!(blocks.iter().all(|block| match block {
            ContentBlock::Text(text) => !text.text.contains("media.bin"),
            _ => true,
        }));
    }

    #[tokio::test]
    async fn retrieves_every_photo_in_a_large_album_over_bounded_pages() {
        const PHOTO_COUNT: usize = 2048;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let server_stop = Arc::clone(&stop);
        let server = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(300);
            let accept_connection = || loop {
                if server_stop.load(Ordering::Acquire) {
                    break None;
                }
                match listener.accept() {
                    Ok((stream, _)) => break Some(stream),
                    Err(error)
                        if error.kind() == io::ErrorKind::WouldBlock
                            && std::time::Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break None,
                }
            };
            let mut served = 0;
            for _ in 0..PHOTO_COUNT {
                let Some(mut stream) = accept_connection() else {
                    return served;
                };
                let mut request = [0_u8; 2048];
                let _ = stream.read(&mut request).unwrap();
                let response = r#"{"ok":true,"result":{"file_id":"photo-file","file_unique_id":"photo-unique","file_size":5,"file_path":"photo.bin"}}"#;
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    response.len(),
                    response
                )
                .unwrap();

                let Some(mut stream) = accept_connection() else {
                    return served;
                };
                let mut request = [0_u8; 2048];
                let _ = stream.read(&mut request).unwrap();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 5\r\nConnection: close\r\n\r\nphoto"
                )
                .unwrap();
                served += 1;
            }
            served
        });
        let bot = Bot::new("123:test").set_api_url(format!("http://{address}/").parse().unwrap());
        let config = TelegramMediaConfig { bot };
        let attachments: Vec<ChatMediaAttachment> = (1..=PHOTO_COUNT)
            .map(|message_id| ChatMediaAttachment {
                message_id: message_id as i32,
                media_kind: "photo".to_owned(),
                file_id: "photo-file".to_owned(),
                file_size: Some(5),
                file_name: None,
                mime_type: Some("image/jpeg".to_owned()),
            })
            .collect();

        let mut total_images = 0;
        let mut page_block_counts = Vec::new();
        for page in attachments.chunks(MAX_MEDIA_PAGE_ATTACHMENTS) {
            let content = retrieve_attachments(&config, page.to_vec()).await;
            assert!(content.len() <= MAX_MEDIA_PAGE_ATTACHMENTS * 2);
            let response = serde_json::to_value(CallToolResult::success(content)).unwrap();
            let blocks = response["content"].as_array().unwrap();
            assert!(blocks.len() <= MAX_MEDIA_PAGE_ATTACHMENTS * 2);
            total_images += blocks
                .iter()
                .filter(|block| block["type"] == "image")
                .count();
            page_block_counts.push(blocks.len());
        }
        stop.store(true, Ordering::Release);
        let served = server.join().unwrap();

        assert_eq!(served, PHOTO_COUNT);
        assert_eq!(total_images, PHOTO_COUNT);
        assert_eq!(
            page_block_counts.len(),
            PHOTO_COUNT.div_ceil(MAX_MEDIA_PAGE_ATTACHMENTS)
        );
        assert!(
            page_block_counts
                .iter()
                .all(|count| *count <= MAX_MEDIA_PAGE_ATTACHMENTS * 2)
        );
    }

    #[tokio::test]
    async fn bounded_media_writer_enforces_the_five_mib_boundary() {
        assert_eq!(MAX_MEDIA_PAGE_RAW_BYTES, 20 * 1024 * 1024);
        let mut writer = BoundedMediaWriter::new(MAX_MEDIA_BYTES as usize);
        let below_limit = vec![0; MAX_MEDIA_BYTES as usize - 1];
        writer.write_all(&below_limit).await.unwrap();
        assert_eq!(writer.bytes.len(), MAX_MEDIA_BYTES as usize - 1);
        writer.write_all(b"x").await.unwrap();
        assert_eq!(writer.bytes.len(), MAX_MEDIA_BYTES as usize);

        let error = writer
            .write_all(b"e")
            .await
            .expect_err("the first byte beyond the limit must fail");

        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert_eq!(writer.bytes.len(), MAX_MEDIA_BYTES as usize);
        assert_eq!(writer.exceeded_at, Some(MAX_MEDIA_BYTES as usize + 1));
    }

    #[test]
    fn attachment_name_drops_paths_and_control_characters() {
        let attachment = ChatMediaAttachment {
            message_id: 7,
            media_kind: "document".to_owned(),
            file_id: "internal-file-id".to_owned(),
            file_size: None,
            file_name: Some("../../private\nreport.txt".to_owned()),
            mime_type: Some("application/pdf".to_owned()),
        };

        assert_eq!(attachment_name(&attachment), "privatereport.txt");
        assert_eq!(resource_mime_type(&attachment), "application/pdf");
    }

    #[test]
    fn media_fallback_names_and_mime_types_are_typed_and_sanitized() {
        let attachment = |media_kind: &str, mime_type: Option<&str>| ChatMediaAttachment {
            message_id: 8,
            media_kind: media_kind.to_owned(),
            file_id: "internal-file-id".to_owned(),
            file_size: None,
            file_name: None,
            mime_type: mime_type.map(str::to_owned),
        };

        let voice = attachment("voice", None);
        assert_eq!(attachment_name(&voice), "telegram-voice.ogg");
        assert_eq!(resource_mime_type(&voice), "audio/ogg");

        let live_photo_clip = attachment("live_photo", None);
        assert_eq!(attachment_name(&live_photo_clip), "telegram-video.mp4");
        assert_eq!(resource_mime_type(&live_photo_clip), "video/mp4");

        let live_photo_still = attachment("live_photo_photo", None);
        assert_eq!(attachment_name(&live_photo_still), "message-8.jpg");
        assert_eq!(resource_mime_type(&live_photo_still), "image/jpeg");

        let animated_sticker = attachment("sticker", Some("application/x-tgsticker"));
        assert_eq!(attachment_name(&animated_sticker), "telegram-sticker.tgs");
        assert_eq!(
            resource_mime_type(&animated_sticker),
            "application/x-tgsticker"
        );

        let document = attachment("document", Some("text/plain\r\nX-Evil: true"));
        assert_eq!(resource_mime_type(&document), "application/octet-stream");
        assert_eq!(
            normalize_mime_type("Application/PDF").as_deref(),
            Some("application/pdf")
        );
    }
}
