//! Sandboxed plugin image reading and encoding shared by `model.invoke` and `image.generate`.

use crate::fs_utils::image_mime_for_extension;
use crate::fs_utils::sandbox::resolve_plugin_file_path;
use crate::limits::MAX_IMAGE_INPUT_BYTES;
use crate::model::ModelInlineImage;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use std::fs::File;
use std::io::Read;
use std::path::Path;

const MAX_DATA_URL_BYTES: usize = 20 * 1024 * 1024;

pub(crate) struct EncodedImageDataUrl {
    pub(crate) data_url: String,
    pub(crate) dimensions: Option<(u32, u32)>,
}

struct LoadedPluginImage {
    mime: &'static str,
    bytes: Vec<u8>,
    dimensions: Option<(u32, u32)>,
}

fn read_plugin_image(
    project_root: &Path,
    plugin_id: &str,
    relative: &str,
    png_only: bool,
) -> Result<LoadedPluginImage, String> {
    let path = resolve_plugin_file_path(project_root, plugin_id, relative)?;
    let mime = path
        .extension()
        .and_then(|ext| ext.to_str())
        .and_then(image_mime_for_extension)
        .ok_or_else(|| {
            "Reference images must be PNG, JPEG or WebP files; SVG and GIF cannot be edited."
                .to_string()
        })?;
    if png_only && mime != "image/png" {
        return Err("Masks and markup must be transparent PNG files.".into());
    }
    let file = File::open(&path)
        .map_err(|error| format!("Failed to read reference image {relative}: {error}"))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("Failed to read reference image {relative}: {error}"))?;
    if !metadata.is_file() || metadata.len() > MAX_IMAGE_INPUT_BYTES {
        return Err(format!(
            "Reference image {relative} is not a file or exceeds {MAX_IMAGE_INPUT_BYTES} bytes."
        ));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_IMAGE_INPUT_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| format!("Failed to read reference image {relative}: {error}"))?;
    if bytes.len() as u64 > MAX_IMAGE_INPUT_BYTES {
        return Err(format!(
            "Reference image {relative} is not a file or exceeds {MAX_IMAGE_INPUT_BYTES} bytes."
        ));
    }
    let dimensions = if mime == "image/png" {
        Some(png_dimensions(&bytes)?)
    } else {
        None
    };
    if png_only && !png_has_alpha(&bytes) {
        return Err("The PNG mask or markup has no alpha channel or transparency palette.".into());
    }
    Ok(LoadedPluginImage {
        mime,
        bytes,
        dimensions,
    })
}

/// Loads a plugin-private image directly into `ModelInlineImage` without formatting or
/// re-splitting a `data:` URL.
pub(crate) fn load_model_image(
    project_root: &Path,
    plugin_id: &str,
    relative: &str,
) -> Result<ModelInlineImage, String> {
    let image = read_plugin_image(project_root, plugin_id, relative, false)?;
    let data_base64 = BASE64.encode(&image.bytes);
    let data_url_len = "data:".len() + image.mime.len() + ";base64,".len() + data_base64.len();
    if data_url_len > MAX_DATA_URL_BYTES {
        return Err(format!(
            "Reference image {relative} exceeds the API data URL limit."
        ));
    }
    Ok(ModelInlineImage {
        name: None,
        mime_type: image.mime.to_string(),
        data_base64,
    })
}

/// Loads a plugin-private image encoded as a `data:<mime>;base64,...` URL for OpenAI image edits.
pub(crate) fn load_image_data_url(
    project_root: &Path,
    plugin_id: &str,
    relative: &str,
    png_only: bool,
) -> Result<EncodedImageDataUrl, String> {
    let image = read_plugin_image(project_root, plugin_id, relative, png_only)?;
    let data_url = format!("data:{};base64,{}", image.mime, BASE64.encode(&image.bytes));
    if data_url.len() > MAX_DATA_URL_BYTES {
        return Err(format!(
            "Reference image {relative} exceeds the API data URL limit."
        ));
    }
    Ok(EncodedImageDataUrl {
        data_url,
        dimensions: image.dimensions,
    })
}

fn png_dimensions(bytes: &[u8]) -> Result<(u32, u32), String> {
    const SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
    if bytes.len() < 33 || bytes[..8] != SIGNATURE {
        return Err("Input is not a valid PNG file.".into());
    }
    let word = |offset: usize| {
        u32::from_be_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ])
    };
    Ok((word(16), word(20)))
}

fn png_has_alpha(bytes: &[u8]) -> bool {
    bytes.len() > 25
        && (matches!(bytes[25], 4 | 6) || bytes.windows(4).any(|window| window == b"tRNS"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn load_model_image_encodes_jpeg_directly_and_rejects_svg() {
        let root =
            std::env::temp_dir().join(format!("daily-image-io-{}", crate::util::unique_stamp()));
        let dir = root.join(".daily/plugin-files/test.plugin");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("sample.jpg"), b"\xff\xd8\xff\xd9").unwrap();
        fs::write(dir.join("vector.svg"), b"<svg/>").unwrap();

        let inline = load_model_image(&root, "test.plugin", "sample.jpg").unwrap();
        assert_eq!(inline.mime_type, "image/jpeg");
        assert_eq!(inline.data_base64, BASE64.encode(b"\xff\xd8\xff\xd9"));
        assert!(load_model_image(&root, "test.plugin", "vector.svg").is_err());

        let _ = fs::remove_dir_all(root);
    }
}
