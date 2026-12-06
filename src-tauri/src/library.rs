//! Rangement en bibliothèque : affiche (`poster.jpg`) et fiche `.nfo` (Kodi/Jellyfin/Plex)
//! dans le dossier dédié d'une vidéo.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use regex::Regex;
use serde_json::Value;

use crate::model::{HttpCtx, JobCtx};
use crate::tools::{command, Tool};

/// Nom (sans extension) de l'affiche dans le dossier de la vidéo.
pub const POSTER_STEM: &str = "poster";

/// Taille maximale d'une image d'affiche.
const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;
/// Taille maximale lue d'une page web.
const MAX_PAGE_BYTES: usize = 3 * 1024 * 1024;

/// Informations écrites dans le `.nfo`.
pub struct NfoInfo<'a> {
    pub title: &'a str,
    pub source_url: &'a str,
    pub duration_s: Option<f64>,
    /// Nom de fichier de l'affiche relatif au dossier (ex. "poster.jpg"), si présente.
    pub poster_file: Option<&'a str>,
}

// ---------------------------------------------------------------- NFO

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // Caractères de contrôle interdits en XML 1.0.
            c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') => {}
            c => out.push(c),
        }
    }
    out
}

/// `YYYY-MM-DD HH:MM:SS` en UTC (sans crate de dates).
fn utc_timestamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Jours depuis 1970-01-01 -> date civile (algorithme de H. Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

fn thumb_tag(poster_file: &str) -> String {
    format!(
        "<thumb aspect=\"poster\">{}</thumb>",
        xml_escape(poster_file)
    )
}

/// Écrit (ou écrase) `<folder>/<stem>.nfo` et renvoie son chemin.
pub fn write_nfo(folder: &Path, stem: &str, info: &NfoInfo<'_>) -> anyhow::Result<PathBuf> {
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<movie>\n");
    let title = xml_escape(info.title);
    xml.push_str(&format!("  <title>{title}</title>\n"));
    xml.push_str(&format!("  <originaltitle>{title}</originaltitle>\n"));
    if let Some(d) = info.duration_s.filter(|d| d.is_finite() && *d > 0.0) {
        xml.push_str(&format!("  <runtime>{}</runtime>\n", (d / 60.0).round() as u64));
    }
    if let Some(p) = info.poster_file {
        xml.push_str(&format!("  {}\n", thumb_tag(p)));
    }
    xml.push_str(&format!("  <dateadded>{}</dateadded>\n", utc_timestamp()));
    xml.push_str(&format!(
        "  <lucamedia_source>{}</lucamedia_source>\n",
        xml_escape(info.source_url)
    ));
    xml.push_str("</movie>\n");

    std::fs::create_dir_all(folder)?;
    let path = folder.join(format!("{stem}.nfo"));
    write_atomic(&path, xml.as_bytes())?;
    Ok(path)
}

fn write_atomic(path: &Path, data: &[u8]) -> anyhow::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, data)
        .map_err(|e| anyhow::anyhow!("Écriture de {} impossible : {e}", tmp.display()))?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        anyhow::bail!("Écriture de {} impossible : {e}", path.display());
    }
    Ok(())
}

/// Met à jour l'affiche d'un .nfo existant : remplace ou insère `<thumb aspect="poster">poster_file</thumb>` avant `</movie>`.
pub fn set_nfo_poster(nfo_path: &Path, poster_file: &str) -> anyhow::Result<()> {
    let content = std::fs::read_to_string(nfo_path)
        .map_err(|e| anyhow::anyhow!("Lecture de {} impossible : {e}", nfo_path.display()))?;
    let tag = thumb_tag(poster_file);
    let re = Regex::new(r#"(?is)<thumb\s+aspect\s*=\s*["']poster["'][^>]*>.*?</thumb>"#)?;
    let updated = if re.is_match(&content) {
        re.replace(&content, regex::NoExpand(&tag)).into_owned()
    } else if let Some(pos) = content.rfind("</movie>") {
        let mut s = String::with_capacity(content.len() + tag.len() + 4);
        s.push_str(content[..pos].trim_end_matches([' ', '\t']));
        if !s.ends_with('\n') {
            s.push('\n');
        }
        s.push_str("  ");
        s.push_str(&tag);
        s.push('\n');
        s.push_str(&content[pos..]);
        s
    } else {
        anyhow::bail!("Fichier .nfo invalide : balise </movie> introuvable");
    };
    write_atomic(nfo_path, updated.as_bytes())
}

// ---------------------------------------------------------------- Affiche

enum ImageKind {
    Jpeg,
    Png,
    Other,
}

fn sniff_image(b: &[u8]) -> ImageKind {
    if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        ImageKind::Jpeg
    } else if b.starts_with(&[0x89, 0x50, 0x4E, 0x47]) {
        ImageKind::Png
    } else {
        ImageKind::Other
    }
}

/// Lit le corps d'une réponse en refusant de dépasser `max` octets.
async fn read_limited(mut resp: reqwest::Response, max: usize) -> anyhow::Result<Vec<u8>> {
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if buf.len() + chunk.len() > max {
            anyhow::bail!("réponse trop volumineuse (plus de {} Mo)", max / (1024 * 1024));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// Télécharge l'image `image_url` dans `<folder>/poster.jpg` (ou poster.png si PNG). Renvoie le chemin écrit.
pub async fn download_poster(
    image_url: &str,
    referer: Option<&str>,
    folder: &Path,
    ctx: &JobCtx,
) -> anyhow::Result<PathBuf> {
    ctx.check()?;
    ctx.info("Téléchargement de l'affiche…");
    let http = HttpCtx::for_url(image_url, referer);
    let req = http
        .apply(HttpCtx::client().get(image_url))
        .timeout(Duration::from_secs(30));
    let resp = tokio::select! {
        _ = ctx.cancel.cancelled() => anyhow::bail!("Annulé"),
        r = req.send() => r.map_err(|e| anyhow::anyhow!("Affiche inaccessible : {e}"))?,
    };
    if !resp.status().is_success() {
        anyhow::bail!("Affiche refusée (HTTP {})", resp.status().as_u16());
    }
    if resp.content_length().is_some_and(|l| l > MAX_IMAGE_BYTES as u64) {
        anyhow::bail!("Affiche trop volumineuse (plus de 20 Mo)");
    }
    let bytes = tokio::select! {
        _ = ctx.cancel.cancelled() => anyhow::bail!("Annulé"),
        r = tokio::time::timeout(Duration::from_secs(60), read_limited(resp, MAX_IMAGE_BYTES)) => match r {
            Ok(r) => r?,
            Err(_) => anyhow::bail!("Téléchargement de l'affiche trop long"),
        },
    };
    if bytes.is_empty() {
        anyhow::bail!("Affiche vide");
    }

    std::fs::create_dir_all(folder)?;
    let jpg = folder.join(format!("{POSTER_STEM}.jpg"));
    let png = folder.join(format!("{POSTER_STEM}.png"));
    let kind = sniff_image(&bytes);
    // Une seule affiche dans le dossier.
    let _ = std::fs::remove_file(&jpg);
    let _ = std::fs::remove_file(&png);

    let out = match kind {
        ImageKind::Jpeg => {
            std::fs::write(&jpg, &bytes)?;
            jpg
        }
        ImageKind::Png => {
            std::fs::write(&png, &bytes)?;
            png
        }
        ImageKind::Other => {
            let tmp = folder.join(format!("{POSTER_STEM}.src.tmp"));
            std::fs::write(&tmp, &bytes)?;
            let res = convert_to_jpeg(&tmp, &jpg, ctx).await;
            let _ = std::fs::remove_file(&tmp);
            res?;
            jpg
        }
    };
    ctx.info(format!(
        "Affiche enregistrée : {}",
        out.file_name().and_then(|n| n.to_str()).unwrap_or(POSTER_STEM)
    ));
    Ok(out)
}

async fn convert_to_jpeg(src: &Path, dst: &Path, ctx: &JobCtx) -> anyhow::Result<()> {
    let mut cmd = command(Tool::Ffmpeg)?;
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-f", "image2", "-i"])
        .arg(src)
        .args(["-frames:v", "1", "-q:v", "2"])
        .arg(dst)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = cmd
        .spawn()
        .map_err(|e| anyhow::anyhow!("Impossible de lancer ffmpeg : {e}"))?;
    let output = tokio::select! {
        _ = ctx.cancel.cancelled() => anyhow::bail!("Annulé"),
        r = tokio::time::timeout(Duration::from_secs(60), child.wait_with_output()) => match r {
            Ok(r) => r?,
            Err(_) => anyhow::bail!("ffmpeg a dépassé le délai pour la conversion de l'affiche"),
        },
    };
    if !output.status.success() || !dst.is_file() {
        let _ = std::fs::remove_file(dst);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let line = stderr.lines().rev().map(str::trim).find(|l| !l.is_empty());
        anyhow::bail!(
            "Conversion de l'affiche impossible : {}",
            line.unwrap_or("échec de ffmpeg")
        );
    }
    Ok(())
}

// ---------------------------------------------------------------- Recherche d'affiche

/// Cherche l'URL de l'affiche d'une page web. Ok(None) si rien trouvé.
pub async fn find_poster_on_page(page_url: &str, ctx: &JobCtx) -> anyhow::Result<Option<String>> {
    ctx.check()?;
    match fetch_page(page_url, ctx).await {
        Ok(html) => {
            if let Some(u) = extract_poster_url(&html, page_url) {
                return Ok(Some(u));
            }
        }
        Err(e) => {
            ctx.check()?;
            ctx.warn(format!("Page illisible pour trouver l'affiche : {e}"));
        }
    }
    ctx.check()?;
    match ytdlp_thumbnail(page_url, ctx).await {
        Ok(found) => Ok(found),
        Err(e) => {
            ctx.check()?;
            ctx.warn(format!("Affiche introuvable via yt-dlp : {e}"));
            Ok(None)
        }
    }
}

async fn fetch_page(page_url: &str, ctx: &JobCtx) -> anyhow::Result<String> {
    let http = HttpCtx::for_url(page_url, None);
    let req = http
        .apply(HttpCtx::client().get(page_url))
        .timeout(Duration::from_secs(20));
    let resp = tokio::select! {
        _ = ctx.cancel.cancelled() => anyhow::bail!("Annulé"),
        r = req.send() => r?,
    };
    if !resp.status().is_success() {
        anyhow::bail!("HTTP {}", resp.status().as_u16());
    }
    // Lecture tronquée : l'en-tête d'une page suffit en général.
    let mut resp = resp;
    let mut buf = Vec::new();
    let read = async {
        while let Some(chunk) = resp.chunk().await? {
            buf.extend_from_slice(&chunk);
            if buf.len() >= MAX_PAGE_BYTES {
                buf.truncate(MAX_PAGE_BYTES);
                break;
            }
        }
        anyhow::Ok(())
    };
    tokio::select! {
        _ = ctx.cancel.cancelled() => anyhow::bail!("Annulé"),
        r = tokio::time::timeout(Duration::from_secs(20), read) => match r {
            Ok(r) => r?,
            Err(_) => {}
        },
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

async fn ytdlp_thumbnail(page_url: &str, ctx: &JobCtx) -> anyhow::Result<Option<String>> {
    const TIMEOUT: Duration = Duration::from_secs(60);
    let mut cmd = command(Tool::YtDlp)?;
    cmd.args([
        "-J",
        "--no-playlist",
        "--skip-download",
        "--no-warnings",
        "--no-check-certificates",
        "--encoding",
        "utf-8",
        "--user-agent",
        crate::model::BROWSER_UA,
    ]);
    cmd.arg(page_url)
        .env("PYTHONIOENCODING", "utf-8")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = cmd
        .spawn()
        .map_err(|e| anyhow::anyhow!("Impossible de lancer yt-dlp : {e}"))?;
    let output = tokio::select! {
        _ = ctx.cancel.cancelled() => anyhow::bail!("Annulé"),
        r = tokio::time::timeout(TIMEOUT, child.wait_with_output()) => match r {
            Ok(r) => r?,
            Err(_) => anyhow::bail!("yt-dlp a dépassé le délai de {} s", TIMEOUT.as_secs()),
        },
    };
    ctx.check()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let line = stderr
            .lines()
            .rev()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("échec sans message");
        anyhow::bail!("{line}");
    }
    let json: Value = serde_json::from_slice(&output.stdout)
        .map_err(|e| anyhow::anyhow!("Réponse yt-dlp illisible : {e}"))?;
    Ok(thumbnail_from_json(&json).and_then(|u| absolutize(&u, page_url)))
}

/// `thumbnail`, sinon la meilleure entrée de `thumbnails` (plus grande `preference`, sinon la dernière).
fn thumbnail_from_json(json: &Value) -> Option<String> {
    let non_empty = |v: &Value| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    if let Some(t) = json.get("thumbnail").and_then(non_empty) {
        return Some(t);
    }
    let list = json.get("thumbnails")?.as_array()?;
    let mut best: Option<(i64, String)> = None;
    for t in list {
        let Some(url) = t.get("url").and_then(non_empty) else {
            continue;
        };
        let pref = t.get("preference").and_then(Value::as_i64).unwrap_or(0);
        // `>=` : à préférence égale, la dernière l'emporte.
        if best.as_ref().map_or(true, |(p, _)| pref >= *p) {
            best = Some((pref, url));
        }
    }
    best.map(|(_, u)| u)
}

// ---------------------------------------------------------------- Extraction HTML

fn decode_entities(s: &str) -> String {
    s.replace("&#x2F;", "/")
        .replace("&#x2f;", "/")
        .replace("&#47;", "/")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&apos;", "'")
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// Résout en absolu et ne garde que http(s).
fn absolutize(raw: &str, page_url: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let abs = match url::Url::parse(page_url).ok().and_then(|b| b.join(raw).ok()) {
        Some(u) => u,
        None => url::Url::parse(raw).ok()?,
    };
    matches!(abs.scheme(), "http" | "https").then(|| abs.to_string())
}

/// Attributs d'une balise, noms en minuscules, valeurs décodées.
fn parse_attrs(tag: &str) -> Vec<(String, String)> {
    let Ok(re) = Regex::new(r#"([a-zA-Z_:][-a-zA-Z0-9_:.]*)\s*=\s*(?:"([^"]*)"|'([^']*)')"#) else {
        return Vec::new();
    };
    re.captures_iter(tag)
        .map(|c| {
            let v = c.get(2).or_else(|| c.get(3)).map(|m| m.as_str()).unwrap_or("");
            (c[1].to_ascii_lowercase(), decode_entities(v))
        })
        .collect()
}

fn attr<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
}

fn tags(html: &str, name: &str) -> Vec<Vec<(String, String)>> {
    let Ok(re) = Regex::new(&format!(r"(?is)<{name}\b[^>]*>")) else {
        return Vec::new();
    };
    re.find_iter(html).map(|m| parse_attrs(m.as_str())).collect()
}

/// Extraction pure (testable) depuis le HTML d'une page.
pub fn extract_poster_url(html: &str, page_url: &str) -> Option<String> {
    let metas = tags(html, "meta");
    let meta_content = |key: &str| -> Option<String> {
        metas.iter().find_map(|a| {
            let k = attr(a, "property").or_else(|| attr(a, "name"))?;
            if !k.trim().eq_ignore_ascii_case(key) {
                return None;
            }
            absolutize(attr(a, "content")?, page_url)
        })
    };
    for key in [
        "og:image:secure_url",
        "og:image",
        "og:image:url",
        "twitter:image",
        "twitter:image:src",
    ] {
        if let Some(u) = meta_content(key) {
            return Some(u);
        }
    }

    for a in tags(html, "link") {
        let is_image_src = attr(&a, "rel")
            .is_some_and(|r| r.split_whitespace().any(|t| t.eq_ignore_ascii_case("image_src")));
        if is_image_src {
            if let Some(u) = attr(&a, "href").and_then(|h| absolutize(h, page_url)) {
                return Some(u);
            }
        }
    }

    for a in tags(html, "video") {
        if let Some(u) = attr(&a, "poster").and_then(|p| absolutize(p, page_url)) {
            return Some(u);
        }
    }

    let re = Regex::new(r#"(?is)"thumbnailUrl"\s*:\s*(?:\[\s*)?"([^"]+)""#).ok()?;
    for c in re.captures_iter(html) {
        let raw = c[1].replace("\\/", "/");
        if let Some(u) = absolutize(&decode_entities(&raw), page_url) {
            return Some(u);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = "https://site.example/a/b/page.html";

    fn tmp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lucamedia-library-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("dossier temporaire");
        d
    }

    #[test]
    fn extract_reversed_attribute_order_and_single_quotes() {
        let html = r#"<head><meta content='https://cdn.example/p.jpg' property='og:image'></head>"#;
        assert_eq!(extract_poster_url(html, PAGE).as_deref(), Some("https://cdn.example/p.jpg"));
    }

    #[test]
    fn extract_relative_url_and_entities() {
        let html = r#"<META NAME="twitter:image" CONTENT="/img/p.jpg?a=1&amp;b=2">"#;
        assert_eq!(
            extract_poster_url(html, PAGE).as_deref(),
            Some("https://site.example/img/p.jpg?a=1&b=2")
        );
        let html = r#"<meta property="og:image" content="../x.png">"#;
        assert_eq!(extract_poster_url(html, PAGE).as_deref(), Some("https://site.example/a/x.png"));
    }

    #[test]
    fn extract_priority_og_before_twitter() {
        let html = r#"<meta name="twitter:image" content="https://t.example/t.jpg">
            <meta property="og:image" content="https://o.example/o.jpg">
            <meta property="og:image:secure_url" content="https://s.example/s.jpg">"#;
        assert_eq!(extract_poster_url(html, PAGE).as_deref(), Some("https://s.example/s.jpg"));
    }

    #[test]
    fn extract_image_src_link_and_video_poster() {
        let html = r#"<link href="/l.jpg" rel="image_src">"#;
        assert_eq!(extract_poster_url(html, PAGE).as_deref(), Some("https://site.example/l.jpg"));
        let html = r#"<video controls poster="thumbs/v.jpg" src="v.mp4"></video>"#;
        assert_eq!(
            extract_poster_url(html, PAGE).as_deref(),
            Some("https://site.example/a/b/thumbs/v.jpg")
        );
    }

    #[test]
    fn extract_json_ld() {
        let html = r#"<script type="application/ld+json">{"@type":"VideoObject","thumbnailUrl":"https:\/\/j.example\/t.jpg"}</script>"#;
        assert_eq!(extract_poster_url(html, PAGE).as_deref(), Some("https://j.example/t.jpg"));
        let html = r#"<script>{"thumbnailUrl": [ "https://j.example/first.jpg", "https://j.example/second.jpg" ]}</script>"#;
        assert_eq!(extract_poster_url(html, PAGE).as_deref(), Some("https://j.example/first.jpg"));
    }

    #[test]
    fn extract_nothing_or_non_http() {
        assert_eq!(extract_poster_url("<html><body>rien</body></html>", PAGE), None);
        let html = r#"<meta property="og:image" content="data:image/png;base64,AAAA">"#;
        assert_eq!(extract_poster_url(html, PAGE), None);
    }

    #[test]
    fn thumbnail_json_selection() {
        let j: Value = serde_json::json!({"thumbnail": "https://a/t.jpg", "thumbnails": []});
        assert_eq!(thumbnail_from_json(&j).as_deref(), Some("https://a/t.jpg"));
        let j: Value = serde_json::json!({"thumbnails": [
            {"url": "https://a/1.jpg", "preference": -5},
            {"url": "https://a/2.jpg", "preference": 3},
            {"url": "https://a/3.jpg", "preference": 1}]});
        assert_eq!(thumbnail_from_json(&j).as_deref(), Some("https://a/2.jpg"));
        let j: Value = serde_json::json!({"thumbnails": [{"url": "https://a/1.jpg"}, {"url": "https://a/9.jpg"}]});
        assert_eq!(thumbnail_from_json(&j).as_deref(), Some("https://a/9.jpg"));
        assert_eq!(thumbnail_from_json(&serde_json::json!({})), None);
    }

    #[test]
    fn nfo_escaping_runtime_and_thumb() {
        let dir = tmp_dir("nfo1");
        let info = NfoInfo {
            title: "Tom & \"Jerry\" <1> l'été",
            source_url: "https://x.example/v?a=1&b=2",
            duration_s: Some(5430.0),
            poster_file: Some("poster.jpg"),
        };
        let p = write_nfo(&dir, "Film", &info).expect("écriture");
        assert_eq!(p, dir.join("Film.nfo"));
        let s = std::fs::read_to_string(&p).expect("lecture");
        assert!(s.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>"));
        assert!(s.contains("<title>Tom &amp; &quot;Jerry&quot; &lt;1&gt; l&apos;été</title>"));
        assert!(s.contains("<originaltitle>Tom &amp; &quot;Jerry&quot; &lt;1&gt; l&apos;été</originaltitle>"));
        assert!(s.contains("<runtime>91</runtime>"));
        assert!(s.contains("<thumb aspect=\"poster\">poster.jpg</thumb>"));
        assert!(s.contains("<lucamedia_source>https://x.example/v?a=1&amp;b=2</lucamedia_source>"));
        assert!(s.contains("<dateadded>"));
        assert!(s.trim_end().ends_with("</movie>"));

        let info = NfoInfo { title: "Sans", source_url: "u", duration_s: None, poster_file: None };
        let p = write_nfo(&dir, "Film", &info).expect("écrasement");
        let s = std::fs::read_to_string(&p).expect("lecture");
        assert!(!s.contains("<runtime>"));
        assert!(!s.contains("<thumb"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nfo_set_poster_insert_then_replace() {
        let dir = tmp_dir("nfo2");
        let info = NfoInfo { title: "T", source_url: "u", duration_s: None, poster_file: None };
        let p = write_nfo(&dir, "T", &info).expect("écriture");
        set_nfo_poster(&p, "poster.jpg").expect("insertion");
        let s = std::fs::read_to_string(&p).expect("lecture");
        assert_eq!(s.matches("<thumb").count(), 1);
        assert!(s.contains("<thumb aspect=\"poster\">poster.jpg</thumb>"));
        assert!(s.find("<thumb").unwrap_or(usize::MAX) < s.find("</movie>").unwrap_or(0));

        set_nfo_poster(&p, "poster.png").expect("remplacement");
        let s = std::fs::read_to_string(&p).expect("lecture");
        assert_eq!(s.matches("<thumb").count(), 1);
        assert!(s.contains("<thumb aspect=\"poster\">poster.png</thumb>"));
        assert!(!s.contains("poster.jpg"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn timestamp_format() {
        let t = utc_timestamp();
        assert_eq!(t.len(), 19);
        assert_eq!(&t[4..5], "-");
        assert_eq!(&t[10..11], " ");
    }
}
