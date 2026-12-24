//! Images given to the model: kept once each in Harxes' own folder, so that
//! chats store only a path and still work when the original file is gone.

use std::hash::{Hash, Hasher};
use std::io::Cursor;
use std::path::{Path, PathBuf};

use harxes_core_domain::domain::value_objects::ImageRef;
use harxes_core_domain::ports::ImageStorePort;
use image::{DynamicImage, ImageFormat, RgbaImage};

/// Longest side sent to a model. Providers shrink larger images anyway.
const MAX_SIDE: u32 = 1568;
const MAX_BYTES: usize = 3_500_000;
const MAX_INPUT_BYTES: usize = 50_000_000;
const MAX_INPUT_SIDE: u32 = 20_000;

#[derive(Debug, Clone)]
pub struct ImageStore {
    dir: PathBuf,
}

impl ImageStore {
    pub fn new(config_dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: config_dir.into().join("images"),
        }
    }

    /// Keep an image from the clipboard, given as raw RGBA pixels.
    pub fn store_pixels(
        &self,
        width: usize,
        height: usize,
        pixels: Vec<u8>,
    ) -> Result<ImageRef, String> {
        let size = u32::try_from(width).ok().zip(u32::try_from(height).ok());
        let image = size
            .and_then(|(width, height)| RgbaImage::from_raw(width, height, pixels))
            .ok_or("The copied image is damaged.")?;
        self.encode(DynamicImage::ImageRgba8(image))
    }

    pub fn store_file(&self, path: &Path) -> Result<ImageRef, String> {
        let name = path.display();
        let size = std::fs::metadata(path)
            .map_err(|error| format!("Could not read {name}: {error}"))?
            .len();
        if size > MAX_INPUT_BYTES as u64 {
            return Err(format!("{name} is too large."));
        }
        let bytes =
            std::fs::read(path).map_err(|error| format!("Could not read {name}: {error}"))?;
        self.store(&bytes)
            .map_err(|error| format!("{name}: {error}"))
    }

    /// Shrink and save a decoded image.
    fn encode(&self, image: DynamicImage) -> Result<ImageRef, String> {
        let image = if image.width().max(image.height()) > MAX_SIDE {
            image.resize(MAX_SIDE, MAX_SIDE, image::imageops::FilterType::CatmullRom)
        } else {
            image
        };
        let encode = |image: &DynamicImage, format| {
            let mut out = Cursor::new(Vec::new());
            image
                .write_to(&mut out, format)
                .map(|()| out.into_inner())
                .map_err(|error| format!("Could not convert the image: {error}"))
        };
        let png = encode(&image, ImageFormat::Png)?;
        if png.len() <= MAX_BYTES {
            return self.save(&png, "png", "image/png");
        }
        // Photos are far smaller as JPEG, which has no transparency.
        let jpeg = encode(&DynamicImage::ImageRgb8(image.to_rgb8()), ImageFormat::Jpeg)?;
        self.save(&jpeg, "jpg", "image/jpeg")
    }

    fn save(&self, bytes: &[u8], extension: &str, media_type: &str) -> Result<ImageRef, String> {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        bytes.hash(&mut hasher);
        let name = format!("{:016x}-{}.{extension}", hasher.finish(), bytes.len());
        let path = self.dir.join(name);
        if !path.exists() {
            let failed = |error: std::io::Error| format!("Could not save the image: {error}");
            std::fs::create_dir_all(&self.dir).map_err(failed)?;
            // Never leave half a file under the final name.
            let partial = path.with_extension(format!("{}.part", std::process::id()));
            std::fs::write(&partial, bytes).map_err(failed)?;
            std::fs::rename(&partial, &path).map_err(failed)?;
        }
        Ok(ImageRef {
            path: path.to_string_lossy().into_owned(),
            media_type: media_type.to_string(),
        })
    }
}

fn decode(bytes: &[u8]) -> Result<DynamicImage, String> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|error| error.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_INPUT_SIDE);
    limits.max_image_height = Some(MAX_INPUT_SIDE);
    reader.limits(limits);
    reader
        .decode()
        .map_err(|error| format!("not a readable image ({error})"))
}

impl ImageStorePort for ImageStore {
    fn store(&self, bytes: &[u8]) -> Result<ImageRef, String> {
        if bytes.len() > MAX_INPUT_BYTES {
            return Err("the image is too large".into());
        }
        let format = image::guess_format(bytes).map_err(|_| "not a supported image".to_string())?;
        let (extension, media_type) = match format {
            ImageFormat::Png => ("png", "image/png"),
            ImageFormat::Jpeg => ("jpg", "image/jpeg"),
            // Passed on as they are: providers read them, this build does not.
            ImageFormat::Gif if bytes.len() <= MAX_BYTES => {
                return self.save(bytes, "gif", "image/gif")
            }
            ImageFormat::WebP if bytes.len() <= MAX_BYTES => {
                return self.save(bytes, "webp", "image/webp")
            }
            ImageFormat::Gif | ImageFormat::WebP => return Err("the image is too large".into()),
            _ => return Err("use a PNG, JPEG, GIF or WebP image".into()),
        };
        let image = decode(bytes)?;
        if image.width().max(image.height()) <= MAX_SIDE && bytes.len() <= MAX_BYTES {
            return self.save(bytes, extension, media_type);
        }
        self.encode(image)
    }
}

/// A small copy for the screen: width, height and RGBA pixels.
pub fn thumbnail(path: &Path, side: u32) -> Option<(usize, usize, Vec<u8>)> {
    let small = decode(&std::fs::read(path).ok()?)
        .ok()?
        .thumbnail(side, side)
        .into_rgba8();
    let size = (small.width() as usize, small.height() as usize);
    Some((size.0, size.1, small.into_raw()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_are_shrunk_kept_once_and_checked() {
        let dir = std::env::temp_dir().join(format!("harxes-images-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = ImageStore::new(&dir);

        let big = store
            .store_pixels(3136, 100, vec![200; 3136 * 100 * 4])
            .unwrap();
        assert_eq!(big.media_type, "image/png");
        let bytes = std::fs::read(&big.path).unwrap();
        let image = decode(&bytes).unwrap();
        assert_eq!((image.width(), image.height()), (1568, 50));

        // Small enough already: the same bytes, stored once.
        assert_eq!(store.store(&bytes).unwrap(), big);
        assert_eq!(std::fs::read_dir(dir.join("images")).unwrap().count(), 1);
        assert_eq!(thumbnail(Path::new(&big.path), 98).unwrap().0, 98);

        assert!(store.store(b"plain text").is_err());
        assert!(store.store(&bytes[..40]).is_err());
        assert!(store.store_pixels(2, 2, vec![0; 3]).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
