//! Parsing of `wc:` pairing links, pasted as text or found in a QR picture.

use anyhow::{Context, Result, bail, ensure};
use image::{DynamicImage, GrayImage, imageops::FilterType};
use rxing::{BarcodeFormat, DecodeHintValue, DecodeHints, helpers::detect_in_luma_with_hints};
use url::Url;

use crate::crypto::{Key, parse_key};

#[derive(Debug, Clone)]
pub struct Pairing {
    pub topic: String,
    pub key: Key,
    pub expires_at: Option<i64>,
}

/// Accepts a bare `wc:` link as well as wallet deep links such as `https://…/wc?uri=wc%3A…`.
pub fn find_link(text: &str) -> Option<String> {
    let text = text.trim();
    if text.starts_with("wc:") {
        return text.split_whitespace().next().map(str::to_owned);
    }
    let url = Url::parse(text).ok()?;
    url.query_pairs()
        .find(|(name, value)| name == "uri" && value.starts_with("wc:"))
        .map(|(_, value)| value.into_owned())
}

pub fn parse(text: &str) -> Result<Pairing> {
    let link =
        find_link(text).context("this is not a WalletConnect link (it must start with wc:)")?;
    let url = Url::parse(&link.replacen("wc://", "wc:", 1)).context("broken wc: link")?;
    let (topic, version) = url
        .path()
        .split_once('@')
        .context("the link has no protocol version")?;
    if version != "2" {
        bail!("WalletConnect v{version} is not supported, v2 is required");
    }
    ensure!(parse_key(topic).is_ok(), "the link has an invalid topic");
    let param = |name: &str| {
        url.query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, v)| v)
    };
    let key = param("symKey").context("the link is cut off: no symKey")?;
    Ok(Pairing {
        topic: topic.to_owned(),
        key: parse_key(&key).context("the link is cut off: incomplete symKey")?,
        expires_at: param("expiryTimestamp").and_then(|value| value.parse().ok()),
    })
}

/// Looks for a pairing link in a QR screenshot.
pub fn from_image(bytes: &[u8]) -> Result<String> {
    let picture = image::load_from_memory(bytes).context("the picture cannot be read")?;
    qr_variants(&flatten(picture))
        .find_map(|variant| read_qr(variant).and_then(|text| find_link(&text)))
        .context("no WalletConnect QR code found in the picture")
}

fn read_qr(picture: GrayImage) -> Option<String> {
    let (width, height) = picture.dimensions();
    let mut hints = DecodeHints::default().with(DecodeHintValue::TryHarder(true));
    let found = detect_in_luma_with_hints(
        picture.into_raw(),
        width,
        height,
        Some(BarcodeFormat::QR_CODE),
        &mut hints,
    );
    Some(found.ok()?.getText().to_owned())
}

/// Puts a transparent picture on white, otherwise the QR background turns black.
fn flatten(picture: DynamicImage) -> GrayImage {
    let rgba = picture.to_rgba8();
    GrayImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let [r, g, b, a] = rgba.get_pixel(x, y).0.map(u32::from);
        let luma = (r * 299 + g * 587 + b * 114) / 1000;
        image::Luma([((luma * a + 255 * (255 - a)) / 255) as u8])
    })
}

/// Dark themes draw light codes on dark, and tiny codes need enlarging.
fn qr_variants(gray: &GrayImage) -> impl Iterator<Item = GrayImage> {
    [1, 2].into_iter().flat_map(move |scale| {
        let (width, height) = (gray.width() * scale, gray.height() * scale);
        let plain = image::imageops::resize(gray, width, height, FilterType::Triangle);
        let mut inverted = plain.clone();
        image::imageops::invert(&mut inverted);
        [plain, inverted]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOPIC: &str = "7f6e504bfad60b485450578e05678ed3e8e8c4751d3c6160be17160d63ec90f9";
    const KEY: &str = "587d5484ce2a2a6ee3ba1962fdd7e8588e06200c46823bd18fbd67def96ad303";

    #[test]
    fn parses_links_and_deep_links() {
        let link =
            format!("wc:{TOPIC}@2?relay-protocol=irn&symKey={KEY}&expiryTimestamp=1705667684");
        let pairing = parse(&format!("  {link}\n")).unwrap();
        assert_eq!(
            (pairing.topic.as_str(), pairing.expires_at),
            (TOPIC, Some(1705667684))
        );
        assert_eq!(hex::encode(pairing.key), KEY);

        let mut deep = Url::parse("https://metamask.app.link/wc").unwrap();
        deep.query_pairs_mut().append_pair("uri", &link);
        assert_eq!(find_link(deep.as_str()), Some(link));
    }

    /// A page screenshot with the dark Reown modal: dots instead of squares, a logo in the middle.
    #[test]
    fn reads_reown_qr_from_screenshot() {
        let link = from_image(include_bytes!("../tests/reown-qr.png")).unwrap();
        assert_eq!(parse(&link).unwrap().topic, TOPIC);
        assert!(from_image(b"not a picture").is_err());
    }

    #[test]
    fn rejects_broken_links() {
        assert!(parse("https://example.com").is_err());
        assert!(parse(&format!("wc:{TOPIC}@1?bridge=x&key={KEY}")).is_err());
        assert!(parse(&format!("wc:{TOPIC}@2?relay-protocol=irn")).is_err());
        assert!(parse(&format!("wc:{TOPIC}@2?symKey=abcd")).is_err());
    }
}
