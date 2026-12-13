//! A prompt's links to files on this machine: the path a `file:` URI names,
//! and the image a linked image file holds.
//!
//! A client that keeps a prompt's images on the machine links to them rather
//! than embedding them. Translation is pure, so the files are read here,
//! between the session and the agent's translation: [`attaching`] turns each
//! image link of a prompt whose file really is an image into that image,
//! which the translation then gives the agent as it gives any image. A link
//! that does not qualify stays a link.

use std::collections::VecDeque;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use tokio::sync::{Semaphore, mpsc};

use crate::acp::v1::schema::{ContentBlock, ImageContent, ResourceLink};
use crate::adapter::AgentCommand;

/// The image types every model API the agents reach takes.
const IMAGE_TYPES: &[&str] = &["image/png", "image/jpeg", "image/gif", "image/webp"];

/// The most bytes [`sniff`] looks at.
const SIGNATURE_LEN: u64 = 12;

/// The most base64 an image may take for the Anthropic API, which refuses an
/// image over 5 MB of base64: the strictest of the model APIs the agents
/// reach.
pub(crate) const ANTHROPIC_IMAGE_MAX: usize = 5 * 1024 * 1024;

/// The most base64 one prompt's images may take together: past it, a link
/// stays a link, so a prompt of many links cannot hold more than this in
/// memory however many images each may be.
pub(crate) const PROMPT_BUDGET: usize = 20 * 1024 * 1024;

/// How long a prompt's images may take to read before its links are given
/// as they are.
const READ_LIMIT: Duration = Duration::from_secs(5);

/// The reads that may run at once, across every session. A read stalled on a
/// hung mount keeps its thread until it returns; past these, links go
/// unread rather than pile up stalled threads.
static READS: Semaphore = Semaphore::const_new(3);

/// How an agent takes the image a prompt links to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Images {
    /// As the image's bytes in base64, up to `max` bytes of base64.
    Data { max: usize },
    /// By the file's path alone: the agent reads the file itself.
    Path,
}

/// How a platform writes a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flavour {
    Unix,
    Windows,
}

/// This platform's [`Flavour`].
const FLAVOUR: Flavour = if cfg!(windows) {
    Flavour::Windows
} else {
    Flavour::Unix
};

/// The escaped path of a `file:` URI naming this machine: no host, or
/// `localhost`.
fn local_part(uri: &str) -> Option<&str> {
    let rest = uri.strip_prefix("file://")?;
    let (host, path) = rest.split_at(rest.find('/')?);
    (host.is_empty() || host.eq_ignore_ascii_case("localhost")).then_some(path)
}

/// `path` with its escapes undone; `None` when an escape hides a separator
/// and `separators` are refused, or when the result is not UTF-8.
fn unescape(path: &str, separators: bool) -> Option<String> {
    let bytes = path.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && let Some(byte) = path
                .get(index + 1..index + 3)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            if !separators && (byte == b'/' || byte == b'\\') {
                return None;
            }
            decoded.push(byte);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

/// Whether `path` starts at a drive, as `C:/` or `C:\`.
fn at_drive(path: &[u8]) -> bool {
    matches!(path, [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic())
}

/// The path a `file:` URI names on this machine, with its escapes undone:
/// `None` for a URI of another scheme or another host. It names a file for
/// an agent to read itself; what the adapter reads is [`readable_path`]'s.
pub(crate) fn file_path(uri: &str) -> Option<String> {
    named_path(uri, FLAVOUR)
}

/// [`file_path`] as `flavour` writes it: on Windows `/C:/a` names `C:/a`.
fn named_path(uri: &str, flavour: Flavour) -> Option<String> {
    let path = unescape(local_part(uri)?, true)?;
    match flavour {
        Flavour::Windows if at_drive(&path.as_bytes()[1..]) => Some(path[1..].to_string()),
        _ => Some(path),
    }
}

/// The path of the file on this machine a `file:` URI names, when the
/// adapter may read it as `flavour` writes paths: never a network path or a
/// device, and never a separator hidden in an escape.
fn readable_path(uri: &str, flavour: Flavour) -> Option<String> {
    let path = unescape(local_part(uri)?, false)?;
    match flavour {
        // `//host/…` may name a network path.
        Flavour::Unix => (!path.starts_with("//")).then_some(path),
        // Only a drive: `\\server\share`, `\\?\` and `\\.\` reach beyond the
        // machine's disks, and reading a share can hand it the user's
        // credentials.
        Flavour::Windows => at_drive(&path.as_bytes()[1..]).then(|| path[1..].to_string()),
    }
}

/// The file `link` links to, when it links to it as an image an agent may be
/// given.
fn linked_image(link: &ResourceLink) -> Option<PathBuf> {
    let mime_type = link.mime_type.as_deref()?.to_ascii_lowercase();
    if !IMAGE_TYPES.contains(&mime_type.as_str()) {
        return None;
    }
    let path = PathBuf::from(readable_path(&link.uri, FLAVOUR)?);
    path.is_absolute().then_some(path)
}

/// The image type `bytes` begin with, of those the model APIs take.
fn sniff(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else {
        None
    }
}

/// The most bytes whose base64 fits within `max` bytes: three bytes take
/// four.
fn most_bytes(max: usize) -> u64 {
    (max / 4) as u64 * 3
}

/// An image read from a file: its data as an agent takes it, and the type its
/// bytes show.
#[derive(Debug)]
struct Loaded {
    data: String,
    mime_type: &'static str,
}

/// Opens `path` for reading without waiting on it: opening a FIFO with no
/// writer would otherwise block.
fn open(path: &Path) -> std::io::Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    options.open(path)
}

/// The image in the file at `path`, taken as `images` says, or `None` when it
/// is not a regular file, does not hold an image of a type the model APIs
/// take, or is over the bound.
fn load(path: &Path, images: Images) -> Option<Loaded> {
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let file = open(path).ok()?;
    // What was opened may not be what was looked at first.
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    let limit = match images {
        Images::Data { max } => most_bytes(max),
        Images::Path => SIGNATURE_LEN,
    };
    if matches!(images, Images::Data { .. }) && metadata.len() > limit {
        return None;
    }
    let mut bytes = Vec::new();
    // One byte past the bound tells a file that grew since its size was read.
    file.take(limit + 1).read_to_end(&mut bytes).ok()?;
    let mime_type = sniff(&bytes)?;
    let data = match images {
        Images::Data { .. } if bytes.len() as u64 > limit => return None,
        Images::Data { .. } => STANDARD.encode(bytes),
        Images::Path => String::new(),
    };
    Some(Loaded { data, mime_type })
}

/// `prompt` with each link to an image file turned into the image, loaded by
/// `load` within `limit` and taken as `images` says, as long as their data
/// together stays within `budget`. Everything else is left as it is, and so
/// is every link when no read of `reads` is free.
async fn read_with<L>(
    mut prompt: Vec<ContentBlock>,
    images: Images,
    budget: usize,
    limit: Duration,
    load: L,
    reads: &'static Semaphore,
) -> Vec<ContentBlock>
where
    L: Fn(&Path, Images) -> Option<Loaded> + Send + 'static,
{
    let linked: Vec<(usize, PathBuf)> = prompt
        .iter()
        .enumerate()
        .filter_map(|(index, block)| match block {
            ContentBlock::ResourceLink(link) => Some((index, linked_image(link)?)),
            _ => None,
        })
        .collect();
    if linked.is_empty() {
        return prompt;
    }
    let Ok(permit) = reads.try_acquire() else {
        return prompt;
    };
    let deadline = Instant::now() + limit;
    // One thread reads the prompt's files: a stalled read keeps it, and the
    // permit, until it returns, and starts no file once the deadline passed.
    let loading = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let mut spent = 0;
        linked
            .into_iter()
            .map(|(index, path)| {
                let loaded = (Instant::now() < deadline)
                    .then(|| load(&path, images))
                    .flatten()
                    .filter(|loaded| spent + loaded.data.len() <= budget);
                spent += loaded.as_ref().map_or(0, |loaded| loaded.data.len());
                (index, loaded)
            })
            .collect::<Vec<_>>()
    });
    let Ok(Ok(loaded)) = tokio::time::timeout(limit, loading).await else {
        return prompt;
    };
    for (index, loaded) in loaded {
        if let Some(loaded) = loaded
            && let ContentBlock::ResourceLink(link) = &prompt[index]
        {
            let image = ImageContent::new(loaded.data, loaded.mime_type).uri(link.uri.clone());
            prompt[index] = ContentBlock::Image(image);
        }
    }
    prompt
}

/// A sender whose prompts reach `agent` with their image links read as
/// `images` says; every other command passes as it is, in the order sent.
/// Dropping the sender drops `agent` once what was sent has reached it, but
/// for a prompt still being read, which is dropped with what followed it.
pub(crate) fn attaching(
    agent: mpsc::UnboundedSender<AgentCommand>,
    images: Images,
) -> mpsc::UnboundedSender<AgentCommand> {
    attaching_with(agent, images, READ_LIMIT, load, &READS)
}

/// [`attaching`], with the files loaded by `load` within `limit`, as `reads`
/// allows.
fn attaching_with<L>(
    agent: mpsc::UnboundedSender<AgentCommand>,
    images: Images,
    limit: Duration,
    load: L,
    reads: &'static Semaphore,
) -> mpsc::UnboundedSender<AgentCommand>
where
    L: Fn(&Path, Images) -> Option<Loaded> + Clone + Send + 'static,
{
    let (commands, mut commanded) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        // What was sent while a prompt was read, to pass after it.
        let mut waiting = VecDeque::new();
        loop {
            let command = match waiting.pop_front() {
                Some(command) => command,
                None => match commanded.recv().await {
                    Some(command) => command,
                    None => break,
                },
            };
            let (id, prompt, delivery, context) = match command {
                AgentCommand::Prompt {
                    id,
                    prompt,
                    context,
                } => (id, prompt, None, context),
                AgentCommand::Deliver {
                    id,
                    prompt,
                    delivery,
                    context,
                } => (id, prompt, Some(delivery), context),
                command => {
                    if agent.send(command).is_err() {
                        break;
                    }
                    continue;
                }
            };
            let reading = read_with(prompt, images, PROMPT_BUDGET, limit, load.clone(), reads);
            tokio::pin!(reading);
            let command = loop {
                tokio::select! {
                    // The session is looked at first: once it closed,
                    // a read that ended at the same moment is not
                    // sent on to it.
                    biased;
                    next = commanded.recv() => match next {
                        Some(next) => waiting.push_back(next),
                        // The session closed while the files were
                        // read: the prompt and what followed it have
                        // nowhere to go.
                        None => return,
                    },
                    prompt = &mut reading => break match delivery {
                        Some(delivery) => AgentCommand::Deliver {
                            id,
                            prompt,
                            delivery,
                            context,
                        },
                        None => AgentCommand::Prompt { id, prompt, context },
                    },
                }
            };
            if agent.send(command).is_err() {
                break;
            }
        }
    });
    commands
}

#[cfg(test)]
mod tests;
