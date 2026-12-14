use mudfish_core::{Link, PageMetadata};
use scraper::{Html, Selector};
use url::Url;

pub mod adaptive;

#[derive(Debug, Clone, Default)]
pub struct ParsedPage {
    pub metadata: PageMetadata,
    pub links: Vec<Link>,
}

/// Parses an HTML document, resolving every discovered link and the
/// canonical URL against `base_url`. Non-http(s) schemes (`mailto:`,
/// `javascript:`, `tel:`, ...) are dropped — they are not crawlable.
/// Extract named fields from HTML using caller-supplied CSS selectors.
///
/// Returns every match's trimmed text for each field name. Invalid selectors
/// yield an empty list for that field rather than failing the whole call.
pub fn extract_fields(
    html: &str,
    selectors: &std::collections::BTreeMap<String, String>,
) -> std::collections::BTreeMap<String, Vec<String>> {
    let document = Html::parse_document(html);
    let mut out = std::collections::BTreeMap::new();
    for (name, selector_str) in selectors {
        let values = match Selector::parse(selector_str) {
            Ok(selector) => document
                .select(&selector)
                .map(|element| element.text().collect::<String>().trim().to_string())
                .filter(|value| !value.is_empty())
                .collect(),
            Err(_) => Vec::new(),
        };
        out.insert(name.clone(), values);
    }
    out
}

pub fn parse_html(html: &str, base_url: &Url) -> ParsedPage {
    parse_document(&Html::parse_document(html), base_url)
}

/// [`parse_html`] plus the page's normalized visible text (see
/// [`visible_text`]), from one parse.
pub fn parse_html_with_text(html: &str, base_url: &Url) -> (ParsedPage, String) {
    let document = Html::parse_document(html);
    let text = document_visible_text(&document);
    (parse_document(&document, base_url), text)
}

/// Elements whose text is never shown to a reader.
const INVISIBLE_ELEMENTS: &[&str] = &[
    "script", "style", "noscript", "template", "svg", "canvas", "iframe",
];

/// The page's normalized visible text, as defined by the snapshot format:
/// the text of `<body>` (the whole document when there is none), skipping
/// [`INVISIBLE_ELEMENTS`], with whitespace runs collapsed to one space and
/// the result trimmed. Stable across fetches of unchanged content, so its
/// hash is a change signal where the raw body's is not.
pub fn visible_text(html: &str) -> String {
    document_visible_text(&Html::parse_document(html))
}

fn document_visible_text(document: &Html) -> String {
    let root = Selector::parse("body")
        .ok()
        .and_then(|selector| document.select(&selector).next())
        .map(|body| *body)
        .unwrap_or_else(|| document.tree.root());
    let mut raw = String::new();
    collect_visible(root, &mut raw);
    let mut out = String::with_capacity(raw.len());
    for word in raw.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

fn collect_visible(node: ego_tree::NodeRef<'_, scraper::Node>, out: &mut String) {
    for child in node.children() {
        match child.value() {
            scraper::Node::Text(text) => {
                out.push_str(text);
            }
            // A space at every element boundary keeps text from adjacent
            // tags apart (`<p>a</p><p>b</p>` is "a b"). It also splits words
            // across inline tags (`a<b>b</b>` is "a b"); that is harmless for
            // a change signal and keeps the definition simple to reproduce.
            scraper::Node::Element(element) if !INVISIBLE_ELEMENTS.contains(&element.name()) => {
                out.push(' ');
                collect_visible(child, out);
            }
            _ => {}
        }
    }
}

fn parse_document(document: &Html, base_url: &Url) -> ParsedPage {
    let title = select_text(document, "title");
    let meta_description = select_meta_content(document, "description");
    let canonical =
        select_link_href(document, "canonical").and_then(|href| resolve(base_url, &href));

    let links = extract_links(document, base_url);

    ParsedPage {
        metadata: PageMetadata {
            title,
            meta_description,
            canonical,
        },
        links,
    }
}

fn select_text(doc: &Html, selector_str: &str) -> Option<String> {
    let selector = Selector::parse(selector_str).ok()?;
    doc.select(&selector).next().and_then(|el| {
        let text: String = el.text().collect();
        let trimmed = text.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

fn select_meta_content(doc: &Html, name: &str) -> Option<String> {
    let selector = Selector::parse(&format!(r#"meta[name="{name}"]"#)).ok()?;
    doc.select(&selector)
        .next()
        .and_then(|el| el.value().attr("content"))
        .map(|s| s.to_string())
}

fn select_link_href(doc: &Html, rel: &str) -> Option<String> {
    let selector = Selector::parse(&format!(r#"link[rel="{rel}"]"#)).ok()?;
    doc.select(&selector)
        .next()
        .and_then(|el| el.value().attr("href"))
        .map(|s| s.to_string())
}

fn extract_links(doc: &Html, base_url: &Url) -> Vec<Link> {
    let selector = match Selector::parse("a[href]") {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };

    doc.select(&selector)
        .filter_map(|el| {
            let href = el.value().attr("href")?;
            let url = resolve(base_url, href)?;
            if url.scheme() != "http" && url.scheme() != "https" {
                return None;
            }
            let anchor_text = {
                let text: String = el.text().collect();
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                }
            };
            let rel = el.value().attr("rel").map(|s| s.to_string());
            Some(Link {
                url,
                anchor_text,
                rel,
            })
        })
        .collect()
}

fn resolve(base: &Url, href: &str) -> Option<Url> {
    base.join(href).ok()
}

/// Minimum visible body text (non-whitespace characters, `<script>`/
/// `<style>` excluded) below which a page with at least one `<script>`
/// tag is flagged as likely needing JavaScript execution to show its real
/// content.
const JS_DEPENDENT_TEXT_THRESHOLD: usize = 200;

/// Heuristic signal for "this page's static HTML is probably a near-empty
/// shell that JavaScript fills in after load" (a client-rendered SPA, or a
/// page whose tags/content are injected by a tag-management script) --
/// the decision `mudfish_browser::BrowserRenderer` exists to act on.
///
/// This is deliberately a cheap, imperfect heuristic, not a real rendering
/// check: a page can have substantial static text *and* still inject
/// additional tags/content via JS (this heuristic would say "no" there),
/// and a page can have sparse text with no real JS dependency at all
/// (e.g. a mostly-image gallery) and still be flagged "yes". Callers that
/// need certainty should render and compare, not trust this alone --
/// treat it as a cost-saving filter (skip the expensive browser render
/// when it's obviously unnecessary), not a correctness guarantee.
pub fn static_html_looks_js_dependent(html: &str) -> bool {
    let document = Html::parse_document(html);

    let has_script = Selector::parse("script")
        .map(|sel| document.select(&sel).next().is_some())
        .unwrap_or(false);
    if !has_script {
        return false;
    }

    // `ElementRef::text()` walks all descendant text nodes, which includes
    // `<script>`/`<style>` contents (html5ever still represents those as
    // text nodes) -- without subtracting them, a near-empty SPA shell
    // with one large inline bootstrap script would be miscounted as
    // "plenty of text" and never escalated.
    let count_chars = |iter: &mut dyn Iterator<Item = &str>| -> usize {
        iter.flat_map(str::chars)
            .filter(|c| !c.is_whitespace())
            .count()
    };

    let body_text_len = Selector::parse("body")
        .ok()
        .and_then(|sel| document.select(&sel).next())
        .map(|body| count_chars(&mut body.text()))
        .unwrap_or(0);

    let script_style_len = Selector::parse("script, style")
        .ok()
        .map(|sel| {
            document
                .select(&sel)
                .map(|el| count_chars(&mut el.text()))
                .sum::<usize>()
        })
        .unwrap_or(0);

    body_text_len.saturating_sub(script_style_len) < JS_DEPENDENT_TEXT_THRESHOLD
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Url {
        Url::parse("https://example.com/blog/post").unwrap()
    }

    const SAMPLE: &str = r#"
        <html>
          <head>
            <title>  My Great Post  </title>
            <meta name="description" content="A post about things.">
            <link rel="canonical" href="https://example.com/blog/post-canonical">
          </head>
          <body>
            <a href="/about">About</a>
            <a href="https://other.com/page">External</a>
            <a href="mailto:hi@example.com">Email us</a>
            <a href="javascript:void(0)">Nope</a>
            <a href="../index.html">  Home  </a>
          </body>
        </html>
    "#;

    #[test]
    fn extracts_title() {
        let page = parse_html(SAMPLE, &base());
        assert_eq!(page.metadata.title.as_deref(), Some("My Great Post"));
    }

    #[test]
    fn extracts_meta_description() {
        let page = parse_html(SAMPLE, &base());
        assert_eq!(
            page.metadata.meta_description.as_deref(),
            Some("A post about things.")
        );
    }

    #[test]
    fn extracts_and_resolves_canonical() {
        let page = parse_html(SAMPLE, &base());
        assert_eq!(
            page.metadata.canonical.as_ref().map(Url::as_str),
            Some("https://example.com/blog/post-canonical")
        );
    }

    #[test]
    fn resolves_relative_links_against_base() {
        let page = parse_html(SAMPLE, &base());
        let hrefs: Vec<String> = page.links.iter().map(|l| l.url.to_string()).collect();
        assert!(hrefs.contains(&"https://example.com/about".to_string()));
        assert!(hrefs.contains(&"https://other.com/page".to_string()));
        assert!(hrefs.contains(&"https://example.com/index.html".to_string()));
    }

    #[test]
    fn drops_non_http_schemes() {
        let page = parse_html(SAMPLE, &base());
        assert!(!page
            .links
            .iter()
            .any(|l| l.url.scheme() == "mailto" || l.url.scheme() == "javascript"));
    }

    #[test]
    fn captures_anchor_text() {
        let page = parse_html(SAMPLE, &base());
        let home = page
            .links
            .iter()
            .find(|l| l.url.path() == "/index.html")
            .unwrap();
        assert_eq!(home.anchor_text.as_deref(), Some("Home"));
    }

    #[test]
    fn handles_malformed_html_without_panicking() {
        let broken = "<html><body><a href='/x'>unterminated<div><p>hi";
        let page = parse_html(broken, &base());
        assert!(!page.links.is_empty());
    }

    #[test]
    fn flags_near_empty_spa_shell_with_script_as_js_dependent() {
        let spa_shell = r#"<html><body>
            <div id="root"></div>
            <script>console.log("bootstrap");</script>
        </body></html>"#;
        assert!(static_html_looks_js_dependent(spa_shell));
    }

    #[test]
    fn does_not_flag_content_rich_page_even_with_a_large_inline_script() {
        let big_script = "x".repeat(5000);
        let content_rich = format!(
            r#"<html><body>
                <article>{}</article>
                <script>var data = "{}";</script>
            </body></html>"#,
            "A real article with plenty of substantive text content. ".repeat(10),
            big_script
        );
        assert!(
            !static_html_looks_js_dependent(&content_rich),
            "a large inline script's source text must not count toward \
             visible body text"
        );
    }

    #[test]
    fn does_not_flag_sparse_page_with_no_script_at_all() {
        let no_script = "<html><body><img src=\"/hero.jpg\"></body></html>";
        assert!(!static_html_looks_js_dependent(no_script));
    }
}

#[cfg(test)]
mod visible_text_tests {
    use super::*;

    #[test]
    fn keeps_body_text_and_drops_invisible_elements() {
        let html = r#"<html><head><title>T</title><style>p{}</style></head><body>
            <h1>Hello</h1><p>first</p><p>second   line</p>
            <script>var x = 1;</script><noscript>enable js</noscript>
            <svg><text>logo</text></svg><template><p>t</p></template>
        </body></html>"#;
        assert_eq!(visible_text(html), "Hello first second line");
    }

    #[test]
    fn markup_only_changes_do_not_change_the_text() {
        let a = r#"<body><div class="a1" data-nonce="123"><p>Price: 10</p></div><script>t=1</script></body>"#;
        let b = r#"<body>
          <div class="z9" data-nonce="456">  <p>Price:   10</p> </div><script>t=2</script></body>"#;
        assert_eq!(visible_text(a), visible_text(b));
        assert_ne!(
            visible_text(a),
            visible_text("<body><p>Price: 11</p></body>")
        );
    }

    #[test]
    fn falls_back_to_the_whole_document_and_shares_one_parse() {
        assert_eq!(visible_text("just text"), "just text");
        let base = Url::parse("https://e.com/").unwrap();
        let (parsed, text) = parse_html_with_text(r#"<title>T</title><a href="/x">go</a>"#, &base);
        assert_eq!(text, "go");
        assert_eq!(parsed.metadata.title.as_deref(), Some("T"));
        assert_eq!(parsed.links.len(), 1);
    }
}

#[cfg(test)]
mod extraction_tests {
    use super::*;

    #[test]
    fn extracts_named_css_fields() {
        let html = r#"<html><body><h1>Title</h1><span class="price"> $10 </span><span class="price">$12</span></body></html>"#;
        let selectors = std::collections::BTreeMap::from([
            ("title".to_string(), "h1".to_string()),
            ("price".to_string(), ".price".to_string()),
        ]);
        let fields = extract_fields(html, &selectors);
        assert_eq!(fields["title"], vec!["Title"]);
        assert_eq!(fields["price"], vec!["$10", "$12"]);
    }

    #[test]
    fn invalid_selector_is_empty_not_fatal() {
        let selectors = std::collections::BTreeMap::from([("bad".to_string(), ":::".to_string())]);
        assert!(extract_fields("<p>x</p>", &selectors)["bad"].is_empty());
    }
}
