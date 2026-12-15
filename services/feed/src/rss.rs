//! RSS 2.0 по постоянным адресам: статьи автора и комментарии к статье.
//!   /rss/author/{handle}
//!   /rss/comments/{did}/{rkey}

use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use pulldown_cmark::{Event, Parser, Tag, TagEnd, html};
use serde_json::Value;

use crate::api::AppState;
use crate::index;
use crate::record::COLLECTION;

pub fn esc(s: &str) -> String {
    s.chars()
        // управляющие символы недопустимы в XML 1.0
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .map(|c| match c {
            '&' => "&amp;".to_string(),
            '<' => "&lt;".to_string(),
            '>' => "&gt;".to_string(),
            '"' => "&quot;".to_string(),
            '\'' => "&apos;".to_string(),
            c => c.to_string(),
        })
        .collect()
}

/// id статьи на сайте — как src/lib/remoteFeed.ts: rkey + 6 последних символов DID
pub fn site_id(did: &str, rkey: &str) -> String {
    let tail: String = did
        .chars()
        .rev()
        .take(6)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("{rkey}-{tail}")
}

pub struct Item {
    pub title: String,
    pub link: String,
    pub guid: String,
    pub description: String,
    pub author: Option<String>,
    pub date: DateTime<Utc>,
}

pub fn channel(
    title: &str,
    link: &str,
    self_url: &str,
    description: &str,
    items: &[Item],
) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<rss version=\"2.0\" xmlns:atom=\"http://www.w3.org/2005/Atom\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\">\n<channel>\n",
    );
    out += &format!(
        "<title>{}</title>\n<link>{}</link>\n<description>{}</description>\n",
        esc(title),
        esc(link),
        esc(description)
    );
    out += &format!(
        "<atom:link href=\"{}\" rel=\"self\" type=\"application/rss+xml\"/>\n<language>ru</language>\n",
        esc(self_url)
    );
    if let Some(first) = items.first() {
        out += &format!(
            "<lastBuildDate>{}</lastBuildDate>\n",
            first.date.to_rfc2822()
        );
    }
    for i in items {
        out += "<item>\n";
        out += &format!(
            "<title>{}</title>\n<link>{}</link>\n<guid isPermaLink=\"false\">{}</guid>\n",
            esc(&i.title),
            esc(&i.link),
            esc(&i.guid)
        );
        out += &format!(
            "<pubDate>{}</pubDate>\n<description>{}</description>\n",
            i.date.to_rfc2822(),
            esc(&i.description)
        );
        if let Some(a) = &i.author {
            out += &format!("<dc:creator>{}</dc:creator>\n", esc(a));
        }
        out += "</item>\n";
    }
    out + "</channel>\n</rss>\n"
}

fn xml(body: String) -> Response {
    (
        [
            (header::CONTENT_TYPE, "application/rss+xml; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=300"),
        ],
        body,
    )
        .into_response()
}

fn excerpt(rec: &Value) -> String {
    rec.get("excerpt")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| {
            rec.get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .chars()
                .take(400)
                .collect()
        })
}

pub async fn author(State(s): State<AppState>, Path(handle): Path<String>) -> Response {
    let handle = handle.trim_end_matches(".xml").to_lowercase();
    if handle.len() > 253 {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Ok(Some(did)) = index::did_by_handle(&s.pool, &handle).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let q = index::Query {
        limit: 50,
        did: Some(did.clone()),
        ..Default::default()
    };
    let Ok(rows) = index::feed(&s.pool, &q).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let items: Vec<Item> = rows
        .iter()
        .map(|r| {
            let rkey = r.uri.rsplit('/').next().unwrap_or_default();
            Item {
                title: r
                    .record
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("Без названия")
                    .to_string(),
                link: format!("{}/article/{}", s.site_url, site_id(&r.did, rkey)),
                guid: r.uri.clone(),
                description: excerpt(&r.record),
                author: Some(handle.clone()),
                date: r.created_at,
            }
        })
        .collect();
    let link = format!("{}/profile/{handle}", s.site_url);
    xml(channel(
        &format!("@{handle} — {}", s.site_name),
        &link,
        &format!("{}/rss/author/{handle}", s.site_url),
        &format!("Статьи @{handle}"),
        &items,
    ))
}

fn plain_text(markdown: &str) -> String {
    Parser::new(markdown)
        .filter_map(|event| match event {
            Event::Text(text) | Event::Code(text) => Some(text.into_string()),
            Event::SoftBreak | Event::HardBreak => Some(" ".into()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn markdown_html(markdown: &str) -> String {
    let mut unsafe_image = false;
    let parser = Parser::new(markdown).filter_map(|event| match event {
        Event::Start(Tag::Image { dest_url, .. }) if !dest_url.starts_with("https://") => {
            unsafe_image = true;
            None
        }
        Event::End(TagEnd::Image) if unsafe_image => {
            unsafe_image = false;
            None
        }
        _ if unsafe_image => None,
        Event::Html(raw) | Event::InlineHtml(raw) => Some(Event::Text(raw)),
        _ => Some(event),
    });
    let mut out = String::new();
    html::push_html(&mut out, parser);
    out
}

fn cdata(value: &str) -> String {
    value
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'))
        .collect::<String>()
        .replace("]]>", "]]]]><![CDATA[>")
}

fn record_date(record: &Value, key: &str, fallback: DateTime<Utc>) -> DateTime<Utc> {
    record
        .get(key)
        .and_then(Value::as_str)
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
        .map(|value| value.with_timezone(&Utc))
        .unwrap_or(fallback)
}

fn yahoo_item(row: &index::Row, site_url: &str) -> Option<String> {
    let record = &row.record;
    if record.get("noindex").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let text = record
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let plain = plain_text(text);
    if plain.split_whitespace().count() < 150 {
        return None;
    }
    let title = record
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("Без названия");
    let mut description = record
        .get("excerpt")
        .and_then(Value::as_str)
        .map(plain_text)
        .unwrap_or_else(|| plain.chars().take(400).collect());
    if description.split_whitespace().count() < 3 {
        description = plain_text(title);
    }
    if description.split_whitespace().count() < 3 {
        return None;
    }
    let published = record_date(record, "createdAt", row.created_at);
    if published > Utc::now() {
        return None;
    }
    let updated = record_date(record, "updatedAt", published);
    let rkey = row.uri.rsplit('/').next().unwrap_or_default();
    let link = format!("{}/article/{}", site_url, site_id(&row.did, rkey));
    let cover = record
        .get("cover")
        .and_then(Value::as_str)
        .filter(|url| url.starts_with("https://"));
    let mut body = String::new();
    if let Some(url) = cover {
        body += &format!(
            "<figure><img src=\"{}\" alt=\"{}\" /><figcaption>{}</figcaption></figure>\n",
            esc(url),
            esc(title),
            esc(title)
        );
    }
    body += &markdown_html(text);
    if body.len() >= 1024 * 1024 {
        return None;
    }
    let category = record
        .get("tags")
        .and_then(Value::as_array)
        .and_then(|tags| tags.first())
        .and_then(Value::as_str)
        .filter(|tag| !tag.trim().is_empty())
        .unwrap_or("News");
    let language = record
        .get("langs")
        .and_then(Value::as_array)
        .and_then(|langs| langs.first())
        .and_then(Value::as_str)
        .unwrap_or("ru");
    let mut item = String::from("<item>\n");
    item += &format!(
        "<title>{}</title>\n<link>{}</link>\n<guid isPermaLink=\"false\">{}</guid>\n<pubDate>{}</pubDate>\n<updated>{}</updated>\n<description>{}</description>\n<category>{}</category>\n<language>{}</language>\n",
        esc(title),
        esc(&link),
        esc(&row.uri),
        published.to_rfc2822(),
        updated.to_rfc2822(),
        esc(&description),
        esc(category),
        esc(language)
    );
    if let Some(author) = &row.handle {
        item += &format!("<dc:creator>{}</dc:creator>\n", esc(author));
    }
    if let Some(url) = cover {
        item += &format!("<media:thumbnail url=\"{}\" />\n", esc(url));
    }
    item += &format!(
        "<content:encoded><![CDATA[\n{}\n]]></content:encoded>\n",
        cdata(&body)
    );
    item += "</item>\n";
    Some(item)
}

pub async fn yahoo(State(s): State<AppState>) -> Response {
    let q = index::Query {
        limit: 100,
        standard: Some(false),
        full: true,
        ..Default::default()
    };
    let rows = match index::feed(&s.pool, &q).await {
        Ok(rows) => rows,
        Err(err) => {
            tracing::error!(%err, "yahoo rss");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<rss xmlns:media=\"http://search.yahoo.com/rss\" xmlns:content=\"http://purl.org/rss/1.0/modules/content/\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" version=\"2.0\">\n<channel>\n",
    );
    out += &format!(
        "<title>{}</title>\n<link>{}</link>\n<description>{}</description>\n<lastBuildDate>{}</lastBuildDate>\n",
        esc(&s.site_name),
        esc(&s.site_url),
        esc(&format!("Новые статьи {}", s.site_name)),
        Utc::now().to_rfc2822()
    );
    for item in rows.iter().filter_map(|row| yahoo_item(row, &s.site_url)) {
        out += &item;
    }
    out += "</channel>\n</rss>\n";
    xml(out)
}

pub async fn comments(
    State(s): State<AppState>,
    Path((did, rkey)): Path<(String, String)>,
) -> Response {
    let rkey = rkey.trim_end_matches(".xml");
    if !did.starts_with("did:") || did.len() > 200 || rkey.is_empty() || rkey.len() > 64 {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let uri = format!("at://{did}/{COLLECTION}/{rkey}");
    let Ok(Some(article)) = index::article(&s.pool, &uri).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(rows) = index::comments_of(&s.pool, &uri, 100, true).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let title = article
        .record
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("Статья")
        .to_string();
    let link = format!("{}/article/{}", s.site_url, site_id(&did, rkey));
    let items: Vec<Item> = rows
        .iter()
        .map(|c| {
            let who = c.handle.clone().unwrap_or_else(|| c.did.clone());
            Item {
                title: format!("@{who}: {}", c.text.chars().take(80).collect::<String>()),
                link: link.clone(),
                guid: c.uri.clone(),
                description: c.text.clone(),
                author: Some(who),
                date: c.created_at,
            }
        })
        .collect();
    xml(channel(
        &format!("Комментарии · {title}"),
        &link,
        &format!("{}/rss/comments/{did}/{rkey}", s.site_url),
        &format!("Обсуждение «{title}»"),
        &items,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_and_builds_valid_channel() {
        assert_eq!(esc("a<b>&\"'\u{1}"), "a&lt;b&gt;&amp;&quot;&apos;");
        assert_eq!(
            site_id("did:plc:3og2bfz2njcduy5z32ajq2gr", "3n25dueyesc2w"),
            "3n25dueyesc2w-ajq2gr"
        );
        let x = channel(
            "T&",
            "https://w",
            "https://w/rss",
            "d",
            &[Item {
                title: "<x>".into(),
                link: "https://w/a".into(),
                guid: "at://g".into(),
                description: "e".into(),
                author: None,
                date: Utc::now(),
            }],
        );
        assert!(x.contains("<title>&lt;x&gt;</title>"));
        assert!(x.contains("<title>T&amp;</title>"));
        assert!(x.starts_with("<?xml"));
    }

    #[test]
    fn yahoo_feed_contains_safe_full_content() {
        let text = format!(
            "Первый абзац. {}\n\n![local](http://example.com/a.png)\n\n<script>alert(1)</script>",
            "слово ".repeat(160)
        );
        let row = index::Row {
            uri: "at://did:plc:123456/media.weat.article/post".into(),
            cid: "cid".into(),
            did: "did:plc:123456".into(),
            handle: Some("author.weat.media".into()),
            created_at: DateTime::parse_from_rfc3339("2026-01-01T10:00:00Z")
                .unwrap()
                .with_timezone(&Utc),
            indexed_at: Utc::now(),
            record: serde_json::json!({
                "title": "Заголовок статьи",
                "text": text,
                "createdAt": "2026-01-01T10:00:00Z",
                "updatedAt": "2026-01-02T11:30:00Z",
                "cover": "https://weat.media/cover.png",
                "tags": ["Technology"],
                "langs": ["ru"]
            }),
            text_length: 1000,
            like_count: 0,
            comment_count: 0,
            score: None,
        };
        let item = yahoo_item(&row, "https://weat.media").unwrap();
        assert!(item.contains("<content:encoded><![CDATA["));
        assert!(item.contains("<media:thumbnail url=\"https://weat.media/cover.png\" />"));
        assert!(item.contains("<category>Technology</category>"));
        assert!(item.contains("<updated>Fri, 2 Jan 2026 11:30:00 +0000</updated>"));
        assert!(item.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(!item.contains("http://example.com/a.png"));
    }

    #[test]
    fn yahoo_feed_skips_short_and_noindex_articles() {
        let row = |text: &str, noindex: bool| index::Row {
            uri: "at://did:plc:123456/media.weat.article/post".into(),
            cid: "cid".into(),
            did: "did:plc:123456".into(),
            handle: None,
            created_at: Utc::now(),
            indexed_at: Utc::now(),
            record: serde_json::json!({
                "title": "Заголовок статьи",
                "text": text,
                "createdAt": "2026-01-01T10:00:00Z",
                "noindex": noindex
            }),
            text_length: text.len() as i32,
            like_count: 0,
            comment_count: 0,
            score: None,
        };
        assert!(yahoo_item(&row("Слишком коротко", false), "https://weat.media").is_none());
        assert!(yahoo_item(&row(&"слово ".repeat(160), true), "https://weat.media").is_none());
    }

    #[test]
    fn cdata_terminators_are_split() {
        assert_eq!(cdata("a]]>b"), "a]]]]><![CDATA[>b");
        assert!(markdown_html("# Заголовок").contains("<h1>Заголовок</h1>"));
    }
}
