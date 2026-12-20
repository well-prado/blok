//! `qr/generate@1`: a text as a QR code (a Pix "copia e cola", a URL, a ticket code), as SVG text
//! or as a black and white PNG in base64, with the error correction level (`L` 7%, `M` 15%, `Q`
//! 25%, `H` 30% of the code can be lost), a quiet zone of `margin` modules and `scale` pixels per
//! module. The PNG is written by hand (1 bit gray, zlib), so the same text gives the same bytes.

use std::fmt::Write as _;
use std::io::Write as _;
use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use qrcode::{Color, EcLevel, QrCode};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, encode, int, node, opt_text, text};

pub const ID: &str = "qr/generate@1";

/// Input `{text, format?, errorCorrection?, scale?, margin?}`; output
/// `{format, mimeType, modules, svg?, contentBase64?}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Makes a QR code of a text, as SVG text or a PNG in base64.",
            "input": { "type": "object", "additionalProperties": false, "required": ["text"],
                "properties": {
                    "text": { "type": "string", "minLength": 1 },
                    "format": { "type": "string", "enum": ["svg", "png"], "default": "svg" },
                    "errorCorrection": { "type": "string", "enum": ["L", "M", "Q", "H"], "default": "M" },
                    "scale": { "type": "integer", "minimum": 1, "maximum": 16, "default": 8,
                        "description": "Pixels per module." },
                    "margin": { "type": "integer", "minimum": 0, "maximum": 16, "default": 4,
                        "description": "Quiet zone around the code, in modules." }
                } },
            "output": { "type": "object", "additionalProperties": false,
                "required": ["format", "mimeType", "modules"],
                "properties": {
                    "format": { "type": "string" },
                    "mimeType": { "type": "string" },
                    "modules": { "type": "integer", "description": "Modules per side, without the margin." },
                    "svg": { "type": "string", "description": "When format is svg." },
                    "contentBase64": { "type": "string", "description": "When format is png." }
                } },
            "errors": ["too_large"],
            "errorMeanings": {
                "too_large": "The text does not fit in a QR code at that error correction level (about 2,900 bytes at L)."
            }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let level = match opt_text(input, "errorCorrection") {
        Some("L") => EcLevel::L,
        Some("Q") => EcLevel::Q,
        Some("H") => EcLevel::H,
        _ => EcLevel::M,
    };
    let code = QrCode::with_error_correction_level(text(input, "text"), level).map_err(|_| {
        call.fail(
            "too_large",
            "The text does not fit in a QR code at that level.",
        )
    })?;
    let grid = Grid {
        width: code.width(),
        dark: code.to_colors().iter().map(|c| *c == Color::Dark).collect(),
        margin: usize::try_from(int(input, "margin", 4).clamp(0, 16)).unwrap_or(4),
    };
    let scale = usize::try_from(int(input, "scale", 8).clamp(1, 16)).unwrap_or(8);
    if opt_text(input, "format") == Some("png") {
        let png = grid
            .png(scale)
            .map_err(|e| BlokError::unexpected(e.to_string(), ID))?;
        return Ok(json!({
            "format": "png", "mimeType": "image/png", "modules": grid.width,
            "contentBase64": encode(&png, "base64").unwrap_or_default()
        }));
    }
    Ok(json!({
        "format": "svg", "mimeType": "image/svg+xml", "modules": grid.width,
        "svg": grid.svg(scale)
    }))
}

/// The modules of a code, dark or light, row by row.
struct Grid {
    width: usize,
    dark: Vec<bool>,
    margin: usize,
}

impl Grid {
    /// Whether the module at `(x, y)` of the image (margin included) is dark.
    fn is_dark(&self, x: usize, y: usize) -> bool {
        let (m, w) = (self.margin, self.width);
        if x < m || y < m || x >= m + w || y >= m + w {
            return false;
        }
        self.dark
            .get((y - m) * w + (x - m))
            .copied()
            .unwrap_or(false)
    }

    fn side(&self) -> usize {
        self.width + 2 * self.margin
    }

    fn svg(&self, scale: usize) -> String {
        let side = self.side();
        let px = side * scale;
        let mut path = String::new();
        for y in 0..side {
            for x in 0..side {
                if self.is_dark(x, y) {
                    let _ = write!(path, "M{x},{y}h1v1h-1z");
                }
            }
        }
        format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{px}\" height=\"{px}\" \
             viewBox=\"0 0 {side} {side}\" shape-rendering=\"crispEdges\">\
             <rect width=\"{side}\" height=\"{side}\" fill=\"#fff\"/>\
             <path fill=\"#000\" d=\"{path}\"/></svg>"
        )
    }

    /// A PNG, 1 bit gray (0 black, 1 white), `scale` pixels per module.
    fn png(&self, scale: usize) -> std::io::Result<Vec<u8>> {
        let px = self.side() * scale;
        let row_bytes = px.div_ceil(8);
        let mut raw = Vec::with_capacity((row_bytes + 1) * px);
        for y in 0..px {
            raw.push(0); // filter: none
            let mut row = vec![0xff_u8; row_bytes];
            for x in 0..px {
                if self.is_dark(x / scale, y / scale)
                    && let Some(byte) = row.get_mut(x / 8)
                {
                    *byte &= !(0x80 >> (x % 8));
                }
            }
            raw.extend_from_slice(&row);
        }
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
        z.write_all(&raw)?;
        let idat = z.finish()?;
        let side = u32::try_from(px).unwrap_or(u32::MAX).to_be_bytes();
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&side);
        ihdr.extend_from_slice(&side);
        ihdr.extend_from_slice(&[1, 0, 0, 0, 0]); // bit depth 1, gray, deflate, no filter, no interlace
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        chunk(&mut out, *b"IHDR", &ihdr);
        chunk(&mut out, *b"IDAT", &idat);
        chunk(&mut out, *b"IEND", &[]);
        Ok(out)
    }
}

fn chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
    out.extend_from_slice(&u32::try_from(data.len()).unwrap_or(u32::MAX).to_be_bytes());
    out.extend_from_slice(&kind);
    out.extend_from_slice(data);
    let mut crc = crc32fast::Hasher::new();
    crc.update(&kind);
    crc.update(data);
    out.extend_from_slice(&crc.finalize().to_be_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid(text: &str) -> Grid {
        let code = QrCode::with_error_correction_level(text, EcLevel::M).unwrap();
        Grid {
            width: code.width(),
            dark: code.to_colors().iter().map(|c| *c == Color::Dark).collect(),
            margin: 4,
        }
    }

    #[test]
    fn finder_patterns_are_in_the_corners() {
        let g = grid("HELLO");
        assert_eq!(g.width, 21);
        assert!(g.is_dark(4, 4) && g.is_dark(10, 4) && !g.is_dark(5, 5) && g.is_dark(6, 6));
        assert!(!g.is_dark(0, 0) && !g.is_dark(28, 28));
    }

    #[test]
    fn png_has_its_header_and_size() {
        let png = grid("HELLO").png(2).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(u32::from_be_bytes([png[16], png[17], png[18], png[19]]), 58);
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
    }
}
