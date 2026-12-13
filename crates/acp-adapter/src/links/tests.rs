use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use pretty_assertions::assert_eq;

use super::*;
use crate::acp::v1::schema::TextContent;
use crate::adapter::PromptId;

/// The bytes a PNG begins with: enough for a file to be taken as one.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
/// [`PNG`] in base64.
const PNG_BASE64: &str = "iVBORw0KGgo=";

fn image_link(uri: &str, mime_type: &str) -> ResourceLink {
    ResourceLink::new("shot.png", uri).mime_type(mime_type.to_string())
}

/// The `file:` URI of `path`, as a client on this platform writes it.
fn file_uri(path: &Path) -> String {
    let path = path
        .to_str()
        .unwrap()
        .replace('\\', "/")
        .replace(' ', "%20");
    let slash = if path.starts_with('/') { "" } else { "/" };
    format!("file://{slash}{path}")
}

/// Reads for the tests that run at once, which the few of [`READS`] would
/// not always serve.
static UNBOUNDED: Semaphore = Semaphore::const_new(Semaphore::MAX_PERMITS);

async fn read(prompt: Vec<ContentBlock>, images: Images) -> Vec<ContentBlock> {
    read_with(prompt, images, PROMPT_BUDGET, READ_LIMIT, load, &UNBOUNDED).await
}

/// A loader that blocks until the returned sender is dropped, as a read on a
/// hung mount does, then finds nothing; and how many times it was called.
fn stalled() -> (
    std::sync::mpsc::Sender<()>,
    Arc<AtomicUsize>,
    impl Fn(&Path, Images) -> Option<Loaded> + Clone + Send + Sync + 'static,
) {
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = Arc::new(Mutex::new(released));
    let calls = Arc::new(AtomicUsize::new(0));
    let called = calls.clone();
    let load = move |_: &Path, _: Images| {
        called.fetch_add(1, Ordering::SeqCst);
        let _ = released.lock().unwrap().recv();
        None
    };
    (release, calls, load)
}

/// Waits until `reads` has `permits` free again.
async fn freed(reads: &Semaphore, permits: usize) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while reads.available_permits() < permits {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the read gave its permit back");
}
#[test]
fn a_file_uri_names_its_path_with_its_escapes_undone() {
    assert_eq!(
        file_path("file:///work/my%20notes.md").as_deref(),
        Some("/work/my notes.md")
    );
    assert_eq!(
        file_path("file://localhost/work/a.md").as_deref(),
        Some("/work/a.md")
    );
}

#[test]
fn a_uri_that_names_no_file_on_this_machine_names_no_path() {
    for uri in [
        "https://example.com/a.png",
        "file://host/a.png",
        "file://server/share/a.png",
        "file://localhost",
    ] {
        assert_eq!(file_path(uri), None, "{uri}");
    }
}

#[test]
fn a_file_uri_with_a_drive_names_the_drive_on_windows() {
    let uri = "file:///C:/shots/a%20b.png";
    assert_eq!(
        named_path(uri, Flavour::Windows).as_deref(),
        Some("C:/shots/a b.png")
    );
    assert_eq!(
        named_path(uri, Flavour::Unix).as_deref(),
        Some("/C:/shots/a b.png")
    );
}

#[test]
fn a_file_on_unix_is_read_by_its_absolute_path() {
    for (uri, path) in [
        ("file:///work/a%20b.png", "/work/a b.png"),
        ("file://localhost/work/a.png", "/work/a.png"),
    ] {
        assert_eq!(
            readable_path(uri, Flavour::Unix).as_deref(),
            Some(path),
            "{uri}"
        );
    }
}

#[test]
fn a_file_on_unix_is_not_read_by_a_network_path_or_a_hidden_separator() {
    for uri in [
        "file:////server/share/a.png",
        "file:///%2Fserver/share/a.png",
        "file:///work%2Fa.png",
        "file:///work/a%5Cb.png",
        "file://host/a.png",
        "file://localhost",
    ] {
        assert_eq!(readable_path(uri, Flavour::Unix), None, "{uri}");
    }
}

#[test]
fn a_file_on_windows_is_read_by_its_drive_path() {
    for (uri, path) in [
        ("file:///C:/shots/a%20b.png", "C:/shots/a b.png"),
        ("file://localhost/d:/a.png", "d:/a.png"),
        ("file:///C:\\shots\\a.png", "C:\\shots\\a.png"),
    ] {
        assert_eq!(
            readable_path(uri, Flavour::Windows).as_deref(),
            Some(path),
            "{uri}"
        );
    }
}

#[test]
fn a_file_on_windows_is_never_read_from_a_share_a_device_or_without_a_drive() {
    for uri in [
        "file:////server/share/a.png",
        "file://///server/share/a.png",
        "file:///\\\\server\\share\\a.png",
        "file:///%5C%5Cserver/share/a.png",
        "file:///%2F%2Fserver/share/a.png",
        "file:///\\\\?\\C:\\a.png",
        "file:///\\\\.\\pipe\\a",
        "file:///C:%2Fa.png",
        "file:///C:%5Ca.png",
        "file:///work/a.png",
        "file:///C:a.png",
        "file:///C:",
        "file://server/share/a.png",
    ] {
        assert_eq!(readable_path(uri, Flavour::Windows), None, "{uri}");
    }
}
#[test]
fn a_link_to_an_image_file_qualifies_by_its_type_whatever_its_case() {
    let path = std::env::temp_dir().join("a b.png");
    for mime_type in ["image/png", "IMAGE/JPEG", "image/gif", "image/webp"] {
        assert_eq!(
            linked_image(&image_link(&file_uri(&path), mime_type)),
            Some(path.clone()),
            "{mime_type}"
        );
    }
}

#[test]
fn a_link_does_not_qualify_without_an_image_type_the_model_apis_take() {
    let uri = file_uri(&std::env::temp_dir().join("a"));
    for mime_type in ["text/plain", "image/svg+xml", "image/heic"] {
        assert_eq!(
            linked_image(&image_link(&uri, mime_type)),
            None,
            "{mime_type}"
        );
    }
    let untyped = ResourceLink::new("a.png", uri);
    assert_eq!(linked_image(&untyped), None);
}

#[test]
fn a_link_that_is_not_to_a_local_file_does_not_qualify() {
    for uri in ["https://example.com/a.png", "file://host/a.png"] {
        assert_eq!(linked_image(&image_link(uri, "image/png")), None, "{uri}");
    }
}

#[test]
fn an_image_is_known_by_the_bytes_it_begins_with() {
    let cases: [(&[u8], Option<&str>); 9] = [
        (PNG, Some("image/png")),
        (b"\xff\xd8\xff\xe0", Some("image/jpeg")),
        (b"GIF87a", Some("image/gif")),
        (b"GIF89a", Some("image/gif")),
        (b"RIFF\0\0\0\0WEBPVP8 ", Some("image/webp")),
        (b"RIFF\0\0\0\0WAVEfmt ", None),
        (b"\x89PNG", None),
        (b"secret", None),
        (b"", None),
    ];
    for (bytes, mime_type) in cases {
        assert_eq!(sniff(bytes), mime_type, "{bytes:?}");
    }
}

#[test]
fn an_image_fits_while_its_base64_is_within_the_bound() {
    // Three bytes take four of base64, a fourth byte four more.
    assert_eq!(most_bytes(4), 3);
    assert_eq!(most_bytes(7), 3);
    assert_eq!(most_bytes(8), 6);
    assert_eq!(most_bytes(0), 0);
}

#[tokio::test]
async fn a_readable_image_link_becomes_the_image_with_its_data_and_uri() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a shot.png");
    std::fs::write(&path, PNG).unwrap();
    let uri = file_uri(&path);
    let prompt = vec![ContentBlock::ResourceLink(image_link(&uri, "image/png"))];

    let read = read(prompt, Images::Data { max: 1024 }).await;

    assert_eq!(
        read,
        vec![ContentBlock::Image(
            ImageContent::new(PNG_BASE64, "image/png").uri(uri)
        )]
    );
}

#[tokio::test]
async fn an_image_takes_the_type_its_bytes_show_not_the_type_the_link_claims() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shot.png");
    std::fs::write(&path, b"GIF89a").unwrap();
    let uri = file_uri(&path);
    let prompt = vec![ContentBlock::ResourceLink(image_link(&uri, "image/png"))];

    for images in [Images::Data { max: 1024 }, Images::Path] {
        let read = read(prompt.clone(), images).await;
        let [ContentBlock::Image(image)] = read.as_slice() else {
            panic!("{images:?}: {read:?}");
        };
        assert_eq!(image.mime_type, "image/gif", "{images:?}");
    }
}

#[tokio::test]
async fn a_file_whose_bytes_are_not_an_image_stays_a_link() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("id_ed25519");
    std::fs::write(&path, b"-----BEGIN OPENSSH PRIVATE KEY-----").unwrap();
    let link = ContentBlock::ResourceLink(image_link(&file_uri(&path), "image/png"));

    for images in [Images::Data { max: 1024 }, Images::Path] {
        let read = read(vec![link.clone()], images).await;
        assert_eq!(read, vec![link.clone()], "{images:?}");
    }
}

#[tokio::test]
async fn an_agent_that_reads_the_file_itself_is_given_the_image_by_its_path_alone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shot.png");
    std::fs::write(&path, PNG).unwrap();
    let uri = file_uri(&path);
    let prompt = vec![ContentBlock::ResourceLink(image_link(&uri, "image/png"))];

    let read = read(prompt, Images::Path).await;

    assert_eq!(
        read,
        vec![ContentBlock::Image(
            ImageContent::new("", "image/png").uri(uri)
        )]
    );
}

#[tokio::test]
async fn an_image_over_the_bound_stays_a_link() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.png");
    std::fs::write(&path, PNG).unwrap();
    let link = ContentBlock::ResourceLink(image_link(&file_uri(&path), "image/png"));

    // Eight bytes take twelve of base64.
    let over = read(vec![link.clone()], Images::Data { max: 8 }).await;
    let within = read(vec![link.clone()], Images::Data { max: 12 }).await;

    assert_eq!(over, vec![link]);
    assert!(matches!(within.as_slice(), [ContentBlock::Image(_)]));
}

#[tokio::test]
async fn a_link_to_a_file_that_cannot_be_read_stays_a_link() {
    let dir = tempfile::tempdir().unwrap();
    let missing = ContentBlock::ResourceLink(image_link(
        &file_uri(&dir.path().join("gone.png")),
        "image/png",
    ));
    let directory = ContentBlock::ResourceLink(image_link(&file_uri(dir.path()), "image/png"));

    for images in [Images::Data { max: 1024 }, Images::Path] {
        let read = read(vec![missing.clone(), directory.clone()], images).await;
        assert_eq!(read, vec![missing.clone(), directory.clone()], "{images:?}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_link_to_a_fifo_stays_a_link_without_waiting_for_a_writer() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shot.png");
    let c_path = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
    // SAFETY: `c_path` is a valid NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
    let link = ContentBlock::ResourceLink(image_link(&file_uri(&path), "image/png"));

    for images in [Images::Data { max: 1024 }, Images::Path] {
        let read = read(vec![link.clone()], images).await;
        assert_eq!(read, vec![link.clone()], "{images:?}");
    }
}

#[tokio::test]
async fn everything_but_image_links_is_left_as_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.md");
    std::fs::write(&path, b"notes").unwrap();
    let prompt = vec![
        ContentBlock::from("look".to_string()),
        ContentBlock::ResourceLink(ResourceLink::new("notes.md", file_uri(&path))),
        ContentBlock::Image(ImageContent::new("aGk=", "image/png")),
    ];

    let read = read(prompt.clone(), Images::Data { max: 1024 }).await;

    assert_eq!(read, prompt);
}

fn hung_link() -> ContentBlock {
    ContentBlock::ResourceLink(image_link(
        &file_uri(&std::env::temp_dir().join("hung.png")),
        "image/png",
    ))
}

#[tokio::test]
async fn an_image_not_read_in_time_stays_a_link() {
    static READS: Semaphore = Semaphore::const_new(1);
    let (release, _, stalled) = stalled();

    let read = read_with(
        vec![hung_link()],
        Images::Data { max: 1024 },
        PROMPT_BUDGET,
        Duration::from_millis(20),
        stalled,
        &READS,
    )
    .await;

    assert_eq!(read, vec![hung_link()]);
    drop(release);
    freed(&READS, 1).await;
}

#[tokio::test]
async fn a_stalled_read_keeps_its_permit_until_it_returns_and_starts_no_link_past_its_deadline() {
    static READS: Semaphore = Semaphore::const_new(1);
    let (release, calls, stalled) = stalled();

    let read = read_with(
        vec![hung_link(), hung_link()],
        Images::Data { max: 1024 },
        PROMPT_BUDGET,
        Duration::from_millis(20),
        stalled,
        &READS,
    )
    .await;

    assert_eq!(read, vec![hung_link(), hung_link()]);
    assert_eq!(READS.available_permits(), 0, "the stalled read holds it");
    drop(release);
    freed(&READS, 1).await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "the second link was due after the deadline"
    );
}

#[tokio::test]
async fn while_every_read_is_taken_a_prompt_goes_with_its_links_unread() {
    static READS: Semaphore = Semaphore::const_new(0);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shot.png");
    std::fs::write(&path, PNG).unwrap();
    let link = ContentBlock::ResourceLink(image_link(&file_uri(&path), "image/png"));

    let read = read_with(
        vec![link.clone()],
        Images::Data { max: 1024 },
        PROMPT_BUDGET,
        READ_LIMIT,
        load,
        &READS,
    )
    .await;

    assert_eq!(read, vec![link]);
}

#[tokio::test]
async fn a_prompt_reaches_the_agent_with_its_images_and_context_and_other_commands_pass_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shot.png");
    std::fs::write(&path, PNG).unwrap();
    let uri = file_uri(&path);
    let (agent, mut commanded) = mpsc::unbounded_channel();
    let commands = attaching_with(
        agent,
        Images::Data { max: 1024 },
        READ_LIMIT,
        load,
        &UNBOUNDED,
    );

    commands
        .send(AgentCommand::Prompt {
            id: PromptId("p1".into()),
            prompt: vec![ContentBlock::ResourceLink(image_link(&uri, "image/png"))],
            context: vec!["Plan first.".into()],
        })
        .unwrap();
    commands.send(AgentCommand::Interrupt).unwrap();

    assert_eq!(
        commanded.recv().await,
        Some(AgentCommand::Prompt {
            id: PromptId("p1".into()),
            prompt: vec![ContentBlock::Image(
                ImageContent::new(PNG_BASE64, "image/png").uri(uri)
            )],
            context: vec!["Plan first.".into()],
        })
    );
    assert_eq!(commanded.recv().await, Some(AgentCommand::Interrupt));
    drop(commands);
    assert_eq!(
        commanded.recv().await,
        None,
        "dropping the sender ends the agent's side"
    );
}

#[tokio::test]
async fn a_prompt_whose_session_closes_while_its_images_are_read_is_dropped_with_what_followed() {
    static READS: Semaphore = Semaphore::const_new(1);
    let (release, _, stalled) = stalled();
    let (agent, mut commanded) = mpsc::unbounded_channel();
    let commands = attaching_with(
        agent,
        Images::Data { max: 1024 },
        Duration::from_secs(60),
        stalled,
        &READS,
    );

    commands
        .send(AgentCommand::Prompt {
            id: PromptId("p1".into()),
            prompt: vec![hung_link()],
            context: Vec::new(),
        })
        .unwrap();
    commands.send(AgentCommand::Interrupt).unwrap();
    drop(commands);

    let reached = tokio::time::timeout(Duration::from_secs(10), commanded.recv())
        .await
        .expect("the closed session's prompt is not waited for");
    assert_eq!(reached, None, "nothing reaches the agent");
    drop(release);
    freed(&READS, 1).await;
}

#[tokio::test]
async fn a_prompt_inlines_its_images_only_up_to_its_budget() {
    let dir = tempfile::tempdir().unwrap();
    let links: Vec<ContentBlock> = (0..3)
        .map(|n| {
            let path = dir.path().join(format!("{n}.png"));
            std::fs::write(&path, PNG).unwrap();
            ContentBlock::ResourceLink(image_link(&file_uri(&path), "image/png"))
        })
        .collect();

    // Each takes twelve bytes of base64: two fit within thirty.
    let read = read_with(
        links.clone(),
        Images::Data { max: 1024 },
        PNG_BASE64.len() * 2 + 6,
        READ_LIMIT,
        load,
        &UNBOUNDED,
    )
    .await;

    assert!(matches!(read[0], ContentBlock::Image(_)));
    assert!(matches!(read[1], ContentBlock::Image(_)));
    assert_eq!(read[2], links[2], "past the budget a link stays a link");
}

#[tokio::test]
async fn a_prompt_read_as_its_session_closes_is_dropped() {
    // Both are ready at once each time: the prompt has nothing to read, and
    // the sender is gone before the relay runs.
    for _ in 0..32 {
        let (agent, mut commanded) = mpsc::unbounded_channel();
        let commands = attaching_with(
            agent,
            Images::Data { max: 1024 },
            READ_LIMIT,
            load,
            &UNBOUNDED,
        );
        commands
            .send(AgentCommand::Prompt {
                id: PromptId("p1".into()),
                prompt: vec![ContentBlock::Text(TextContent::new("hi"))],
                context: Vec::new(),
            })
            .unwrap();
        drop(commands);

        assert_eq!(commanded.recv().await, None);
    }
}
