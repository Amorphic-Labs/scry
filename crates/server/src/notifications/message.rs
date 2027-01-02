use crate::curl::Request;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{Address, Format};

/// A message: what happened, and the page of the web app that shows it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Message {
    /// The page's path, such as `/monitors/<id>`.
    page: String,
    /// What happened.
    #[serde(flatten)]
    event: Event,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Event {
    Test,
}

impl Message {
    pub(super) fn test() -> Self {
        Self {
            page: "/settings".into(),
            event: Event::Test,
        }
    }

    fn words(&self, _now: DateTime<Utc>, has_link: bool) -> Words {
        match &self.event {
            Event::Test => Words {
                mark: "",
                priority: "default",
                title: "Test from scry".into(),
                text: if has_link {
                    "It works. Open it to check that its link reaches scry."
                } else {
                    "It works. No link is included because scry has no address for other devices."
                }
                .into(),
            },
        }
    }

    pub(super) fn request(
        &self,
        address: &Address,
        format: Format,
        app_url: Option<&str>,
        now: DateTime<Utc>,
    ) -> Request {
        let Words {
            mark,
            priority,
            title,
            text,
        } = self.words(now, app_url.is_some());
        let link = app_url.map(|origin| format!("{origin}{}", self.page));
        let mut url = address.url().clone();
        match format {
            Format::Ntfy => {
                let request = Request::post(&url, &text)
                    .header("Content-Type", "")
                    .header("Title", &format!("{mark}{title}"))
                    .header("Priority", priority);
                match link {
                    Some(link) => request.header("Click", &link),
                    None => request,
                }
            }
            Format::Slack => {
                let title = slack(&title);
                let title = match link {
                    Some(link) => format!("<{link}|{title}>"),
                    None => title,
                };
                Request::json(
                    &url,
                    &json!({"text":format!("{mark}{title}\n{}",slack(&text)),"unfurl_links":false,"unfurl_media":false}),
                )
            }
            Format::Discord => {
                let pairs: Vec<_> = url
                    .query_pairs()
                    .filter(|(k, _)| k != "wait")
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect();
                url.query_pairs_mut()
                    .clear()
                    .extend_pairs(pairs)
                    .append_pair("wait", "true");
                let title = discord(&title);
                let title = match link {
                    Some(link) => format!("[{title}](<{link}>)"),
                    None => title,
                };
                let content = format!("{mark}{title}\n{}", discord(&text))
                    .chars()
                    .take(2000)
                    .collect::<String>();
                Request::json(
                    &url,
                    &json!({"content":content,"allowed_mentions":{"parse":[]}}),
                )
            }
            Format::Json => {
                let mut body = json!(self.event);
                body["title"] = json!(title);
                body["text"] = json!(text);
                if let Some(link) = link {
                    body["link"] = json!(link);
                }
                Request::json(&url, &body)
            }
        }
    }
}

struct Words {
    mark: &'static str,
    priority: &'static str,
    title: String,
    text: String,
}

fn slack(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn discord(text: &str) -> String {
    let mut escaped = String::new();
    for ch in text.chars() {
        if "\\*_~`|[]<>#".contains(ch) {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}
