//! Sends notes to Notion: one page per channel, and in it one page per lecture.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

const API: &str = "https://api.notion.com/v1";
const VERSION: &str = "2022-06-28";
/// Notion's limits per request and per text.
const MAX_BLOCKS: usize = 100;
const MAX_TEXT: usize = 2000;

/// Which Notion pages this app created, so that sending again updates instead of duplicating.
#[derive(Default, Serialize, Deserialize)]
struct Pages {
    parent: String,
    folders: BTreeMap<String, String>,
    notes: BTreeMap<String, Page>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Page {
    id: String,
    url: String,
}

pub struct Notion {
    agent: ureq::Agent,
    base: String,
    token: String,
    parent: String,
    pages_file: PathBuf,
}

/// A refusal from Notion, as opposed to a network failure.
#[derive(Debug)]
struct ApiError {
    status: u16,
    message: String,
}

impl std::error::Error for ApiError {}
impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self.status {
            401 => write!(f, "Notion does not accept this token"),
            404 => write!(
                f,
                "Notion cannot find the page. Open it, choose Connections in its menu, and add \
                 your integration"
            ),
            _ => write!(f, "Notion answered {}: {}", self.status, self.message),
        }
    }
}

impl Notion {
    /// `parent` is the link or id of the page to file notes under.
    pub fn new(token: String, parent: &str, data_dir: &Path) -> Result<Self> {
        Self::with_base(API, token, parent, data_dir)
    }

    fn with_base(base: &str, token: String, parent: &str, data_dir: &Path) -> Result<Self> {
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::NativeTls)
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .build();
        let config = ureq::Agent::config_builder()
            .tls_config(tls)
            .timeout_global(Some(Duration::from_secs(30)))
            .http_status_as_error(false)
            .build();
        Ok(Self {
            agent: config.into(),
            base: base.to_owned(),
            token,
            parent: page_id(parent).context("This does not look like a Notion page link")?,
            pages_file: data_dir.join("notion-pages.json"),
        })
    }

    /// Checks that the token works and can reach the parent page.
    pub fn check(&self) -> Result<()> {
        self.call("GET", &format!("pages/{}", self.parent), None).map(drop)
    }

    /// Creates or replaces the page for a note and returns its link.
    pub fn send(&self, relative: &str, markdown: &str) -> Result<String> {
        let mut pages = self.load_pages();
        let folder = relative.rsplit_once('/').map_or("Notes", |(folder, _)| folder);
        let title = markdown.lines().find_map(|l| l.strip_prefix("# ")).unwrap_or(relative);
        let (blocks, transcript) = blocks(markdown);
        let (first, rest) = blocks.split_at(blocks.len().min(MAX_BLOCKS));

        let page = match pages.folders.get(folder).cloned() {
            Some(id) => match self.create_page(&id, title, first) {
                // The user deleted the channel page, so start a new one.
                Err(e) if e.downcast_ref::<ApiError>().is_some_and(|e| e.status == 404 || e.status == 400) => {
                    let id = self.create_folder(folder, &mut pages)?;
                    self.create_page(&id, title, first)?
                }
                other => other?,
            },
            None => {
                let id = self.create_folder(folder, &mut pages)?;
                self.create_page(&id, title, first)?
            }
        };
        let filled = self.fill(&page.id, rest, &transcript);
        if let Err(e) = filled {
            // Do not leave half a page behind.
            self.trash(&page.id).ok();
            return Err(e);
        }
        // The new page is complete, so the one from last time can go to Notion's trash.
        let old = pages.notes.insert(relative.to_owned(), page.clone());
        self.store_pages(&pages)?;
        if let Some(old) = old
            && let Err(e) = self.trash(&old.id)
        {
            tracing::warn!("Cannot remove the previous Notion page: {e:#}");
        }
        Ok(page.url)
    }

    /// The Notion link of a note that was sent before.
    pub fn link(data_dir: &Path, relative: &str) -> Option<String> {
        let text = std::fs::read_to_string(data_dir.join("notion-pages.json")).ok()?;
        serde_json::from_str::<Pages>(&text).ok()?.notes.remove(relative).map(|p| p.url)
    }

    fn fill(&self, page: &str, rest: &[Value], transcript: &[Value]) -> Result<()> {
        self.append(page, rest)?;
        if transcript.is_empty() {
            return Ok(());
        }
        let toggle = json!({
            "object": "block", "type": "toggle",
            "toggle": { "rich_text": text("Full timestamped transcript") }
        });
        let added = self.append(page, &[toggle])?;
        self.append(added.last().context("Notion returned no block")?, transcript)?;
        Ok(())
    }

    fn create_folder(&self, name: &str, pages: &mut Pages) -> Result<String> {
        let page = self.create_page(&self.parent, name, &[])?;
        pages.folders.insert(name.to_owned(), page.id.clone());
        self.store_pages(pages)?;
        Ok(page.id)
    }

    fn create_page(&self, parent: &str, title: &str, children: &[Value]) -> Result<Page> {
        let title = title.replace("&lt;", "<");
        let body = json!({
            "parent": { "page_id": parent },
            "properties": { "title": { "title": text(&title) } },
            "children": children,
        });
        Ok(serde_json::from_value(self.call("POST", "pages", Some(body))?)?)
    }

    /// Adds blocks in order and returns their ids.
    fn append(&self, parent: &str, blocks: &[Value]) -> Result<Vec<String>> {
        let mut ids = Vec::new();
        for batch in blocks.chunks(MAX_BLOCKS) {
            let path = format!("blocks/{parent}/children");
            let answer = self.call("PATCH", &path, Some(json!({ "children": batch })))?;
            let added = answer["results"].as_array().into_iter().flatten();
            ids.extend(added.filter_map(|b| b["id"].as_str()).map(str::to_owned));
        }
        Ok(ids)
    }

    fn trash(&self, page: &str) -> Result<()> {
        self.call("PATCH", &format!("pages/{page}"), Some(json!({ "archived": true }))).map(drop)
    }

    fn call(&self, method: &str, path: &str, body: Option<Value>) -> Result<Value> {
        for attempt in 0.. {
            let request = ureq::http::Request::builder()
                .method(method)
                .uri(format!("{}/{path}", self.base))
                .header("Authorization", format!("Bearer {}", self.token))
                .header("Notion-Version", VERSION)
                .header("Content-Type", "application/json")
                .body(body.as_ref().map(Value::to_string).unwrap_or_default())?;
            let mut response = self.agent.run(request).context("Cannot reach Notion")?;
            let status = response.status().as_u16();
            if status == 429 && attempt < 4 {
                let wait = response.headers().get("Retry-After");
                let wait = wait.and_then(|w| w.to_str().ok()?.parse().ok()).unwrap_or(1);
                std::thread::sleep(Duration::from_secs(wait).min(Duration::from_secs(20)));
                continue;
            }
            let answer: Value =
                serde_json::from_str(&response.body_mut().read_to_string()?).unwrap_or_default();
            if status >= 300 {
                let message = answer["message"].as_str().unwrap_or("no details").to_owned();
                bail!(ApiError { status, message });
            }
            return Ok(answer);
        }
        unreachable!()
    }

    fn load_pages(&self) -> Pages {
        let text = std::fs::read_to_string(&self.pages_file).unwrap_or_default();
        let pages: Pages = serde_json::from_str(&text).unwrap_or_default();
        // Filed under another page now, so nothing there can be updated.
        if pages.parent == self.parent { pages } else { Pages { parent: self.parent.clone(), ..Default::default() } }
    }

    fn store_pages(&self, pages: &Pages) -> Result<()> {
        crate::nlp::exporter::save(&self.pages_file, &serde_json::to_string_pretty(pages)?)
    }
}

/// Finds the 32-digit id at the end of a Notion link.
fn page_id(link: &str) -> Option<String> {
    let path = link.trim().split(['?', '#']).next()?.trim_end_matches('/');
    let digits: String = path.rsplit('/').next()?.chars().filter(|c| *c != '-').collect();
    let id = digits.get(digits.len().checked_sub(32)?..)?;
    id.chars().all(|c| c.is_ascii_hexdigit()).then(|| id.to_ascii_lowercase())
}

/// Converts our own Markdown to Notion blocks: the notes, and the transcript lines.
fn blocks(markdown: &str) -> (Vec<Value>, Vec<Value>) {
    let mut notes = Vec::new();
    let mut transcript = Vec::new();
    let mut in_transcript = false;
    for line in markdown.lines().map(|l| l.replace("&lt;", "<")) {
        let block = |kind: &str, rich: Value| json!({ "object": "block", "type": kind, kind: { "rich_text": rich } });
        if line.starts_with("<details>") {
            in_transcript = true;
        } else if line.is_empty() || line.starts_with("# ") || line.starts_with("</") || line.starts_with("<summary>") {
        } else if let Some(heading) = line.strip_prefix("### ") {
            notes.push(block("heading_3", text(heading)));
        } else if let Some(heading) = line.strip_prefix("## ") {
            notes.push(block("heading_2", text(heading)));
        } else {
            let content = line.strip_prefix("- ").map_or(line.trim_matches('_'), |l| l);
            let kind = if line.starts_with("- ") { "bulleted_list_item" } else { "paragraph" };
            let target = if in_transcript { &mut transcript } else { &mut notes };
            target.push(block(kind, inline(content)));
        }
    }
    (notes, transcript)
}

/// Handles the `code` and **bold** that our notes use.
fn inline(line: &str) -> Value {
    let mut parts = Vec::new();
    for (i, piece) in line.split('`').enumerate() {
        if i % 2 == 1 {
            parts.push(json!({ "type": "text", "text": { "content": piece }, "annotations": { "code": true } }));
            continue;
        }
        for (j, run) in piece.split("**").enumerate() {
            for chunk in split_text(run) {
                parts.push(json!({ "type": "text", "text": { "content": chunk }, "annotations": { "bold": j % 2 == 1 } }));
            }
        }
    }
    parts.truncate(MAX_BLOCKS);
    json!(parts)
}

fn text(content: &str) -> Value {
    json!(split_text(content).map(|t| json!({ "type": "text", "text": { "content": t } })).collect::<Vec<_>>())
}

fn split_text(content: &str) -> impl Iterator<Item = String> {
    let chars: Vec<char> = content.chars().collect();
    let pieces: Vec<String> = chars.chunks(MAX_TEXT / 2).map(|c| c.iter().collect()).collect();
    pieces.into_iter()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;

    #[test]
    fn page_links_are_understood() {
        let id = "0123456789abcdef0123456789abcdef";
        for link in [
            format!("https://www.notion.so/me/My-Notes-{id}?pvs=4"),
            format!("https://www.notion.so/{id}"),
            "01234567-89ab-cdef-0123-456789ABCDEF".into(),
        ] {
            assert_eq!(page_id(&link).as_deref(), Some(id), "{link}");
        }
        assert_eq!(page_id("https://www.notion.so/me/home"), None);
    }

    /// A tiny stand-in for Notion that answers `count` requests and records them.
    fn fake_notion(answers: Vec<(u16, &'static str)>) -> (String, mpsc::Receiver<(String, Value)>) {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for (status, answer) in answers {
                let (stream, _) = server.accept().unwrap();
                let mut reader = BufReader::new(stream);
                let (mut head, mut length) = (String::new(), 0);
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                        length = n.trim().parse().unwrap();
                    }
                    head += &line;
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let request = head.lines().next().unwrap().replace(" HTTP/1.1", "");
                assert!(head.to_lowercase().contains("authorization: bearer sample"));
                tx.send((request, serde_json::from_slice(&body).unwrap_or_default())).unwrap();
                write!(
                    reader.get_mut(),
                    "HTTP/1.1 {status} X\r\nRetry-After: 0\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{answer}",
                    answer.len()
                )
                .unwrap();
            }
        });
        (base, rx)
    }

    #[test]
    fn notes_are_filed_by_channel_split_in_batches_and_replaced_on_resend() {
        let dir = std::env::temp_dir().join(format!("lecturenexus-notion-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bullets = |n| (0..n).map(|i| format!("- `[00:0{}]` line {i}\n", i % 10)).collect::<String>();
        let md = format!(
            "# Trees\n- **Duration:** 1m\n\n## Notes\n{}\n<details>\n<summary>T</summary>\n\n{}\n</details>\n",
            bullets(120),
            bullets(150)
        );
        const PAGE: &str = r#"{"id":"page","url":"https://notion.example/page"}"#;
        const ADDED: &str = r#"{"results":[{"id":"block"}]}"#;
        let (base, requests) = fake_notion(vec![
            (429, "{}"), (200, r#"{"id":"channel","url":"u"}"#), (200, PAGE), (200, ADDED), (200, ADDED), (200, ADDED), (200, ADDED),
            // Second send: the channel page is known, and the old page is trashed at the end.
            (200, r#"{"id":"page2","url":"https://notion.example/page2"}"#), (200, "{}"),
            (401, "{}"),
        ]);
        let notion = Notion::with_base(&base, "sample".into(), &"a".repeat(32), &dir).unwrap();

        assert_eq!(notion.send("CS Channel/Trees.md", &md).unwrap(), "https://notion.example/page");
        let sent: Vec<_> = requests.try_iter().skip(1).collect();
        let children = |i: usize| sent[i].1["children"].as_array().unwrap().len();
        assert_eq!(sent[0].1["properties"]["title"]["title"][0]["text"]["content"], "CS Channel");
        assert_eq!(sent[1].1["parent"]["page_id"], "channel");
        assert_eq!((children(1), children(2)), (100, 22), "122 blocks in two requests");
        assert_eq!(sent[4].0, "PATCH /blocks/block/children", "the transcript goes in the toggle");
        assert_eq!((children(4), children(5)), (100, 50));

        assert!(notion.send("CS Channel/Trees.md", "# Trees\n- short").is_ok());
        let sent: Vec<_> = requests.try_iter().collect();
        assert_eq!(sent[1], ("PATCH /pages/page".into(), json!({ "archived": true })));
        assert!(Notion::link(&dir, "CS Channel/Trees.md").unwrap().ends_with("page2"));

        assert!(notion.check().unwrap_err().to_string().contains("does not accept"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
