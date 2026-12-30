use std::io::Cursor;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use image::{DynamicImage, ImageFormat};
use redis::AsyncCommands;
use redis::aio::ConnectionManager;
use reqwest::Client;

use render::skin::{OutputType, Pose, RenderOutput, Renderer, Skin};

use crate::MojangClient;

const USER_AGENT: &str = "Coral/1.0";
const CACHE_TTL_SECS: u64 = 10 * 60;

#[derive(Clone)]
pub struct SkinImage {
    pub data: DynamicImage,
    pub slim: bool,
}

#[async_trait]
pub trait SkinProvider: Send + Sync {
    async fn fetch(&self, uuid: &str, width: u32, height: u32) -> Option<SkinImage>;
    async fn fetch_with_url(
        &self,
        uuid: &str,
        skin_url: &str,
        slim: bool,
        width: u32,
        height: u32,
    ) -> Option<SkinImage>;
    async fn fetch_face(&self, uuid: &str, size: u32) -> Option<Vec<u8>>;
}

pub struct LocalSkinProvider {
    http: Client,
    mojang: MojangClient,
    renderer: Arc<Mutex<Renderer>>,
    redis: ConnectionManager,
}

impl LocalSkinProvider {
    pub fn new(mojang: MojangClient, redis: ConnectionManager) -> Option<Self> {
        let http = Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .ok()?;

        let renderer = Renderer::new().ok()?;

        Some(Self {
            http,
            mojang,
            renderer: Arc::new(Mutex::new(renderer)),
            redis,
        })
    }

    async fn download_skin(&self, skin_url: &str) -> Option<Skin> {
        let bytes = self
            .http
            .get(skin_url)
            .header("User-Agent", USER_AGENT)
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?
            .bytes()
            .await
            .ok()?;
        Skin::from_bytes(&bytes).ok()
    }

    // The GPU readback blocks its thread, so it must stay off the async workers.
    async fn render(&self, skin: Skin, output: OutputType) -> Option<RenderOutput> {
        let renderer = Arc::clone(&self.renderer);
        tokio::task::spawn_blocking(move || {
            let renderer = renderer.lock().unwrap_or_else(PoisonError::into_inner);
            renderer.render(&skin, &Pose::standing(), output).ok()
        })
        .await
        .ok()
        .flatten()
    }

    async fn download_and_render(
        &self,
        uuid: &str,
        skin_url: &str,
        slim_override: Option<bool>,
        width: u32,
        height: u32,
    ) -> Option<SkinImage> {
        let mut skin = self.download_skin(skin_url).await?;
        if let Some(slim) = slim_override {
            skin.set_slim(slim);
        }

        let slim = skin.is_slim();
        let output = self
            .render(skin, OutputType::full_body(width, height))
            .await?;

        let skin_image = SkinImage {
            data: DynamicImage::ImageRgba8(output.image),
            slim,
        };

        self.cache_set(uuid, width, height, &skin_image).await;
        Some(skin_image)
    }

    async fn cache_get(&self, uuid: &str, width: u32, height: u32) -> Option<SkinImage> {
        let data: Vec<u8> = self
            .redis
            .clone()
            .get(cache_key(uuid, width, height))
            .await
            .ok()?;
        let (&slim, png) = data.split_first()?;
        let image = tokio::task::spawn_blocking({
            let png = png.to_vec();
            move || image::load_from_memory_with_format(&png, ImageFormat::Png).ok()
        })
        .await
        .ok()
        .flatten()?;
        if image.width() != width || image.height() != height {
            return None;
        }
        Some(SkinImage {
            data: image,
            slim: slim != 0,
        })
    }

    async fn cache_set(&self, uuid: &str, width: u32, height: u32, skin: &SkinImage) {
        let image = skin.data.clone();
        let slim = skin.slim;
        let encoded = tokio::task::spawn_blocking(move || {
            let mut buf = Cursor::new(vec![slim as u8]);
            buf.set_position(1);
            image.write_to(&mut buf, ImageFormat::Png).ok()?;
            Some(buf.into_inner())
        })
        .await
        .ok()
        .flatten();
        let Some(encoded) = encoded else {
            return;
        };
        let _: Result<(), _> = self
            .redis
            .clone()
            .set_ex(cache_key(uuid, width, height), encoded, CACHE_TTL_SECS)
            .await;
    }
}

fn cache_key(uuid: &str, width: u32, height: u32) -> String {
    format!("cache:skin:png:{uuid}:{width}x{height}")
}

#[async_trait]
impl SkinProvider for LocalSkinProvider {
    async fn fetch(&self, uuid: &str, width: u32, height: u32) -> Option<SkinImage> {
        if let Some(cached) = self.cache_get(uuid, width, height).await {
            return Some(cached);
        }

        let profile = self.mojang.get_profile(uuid).await.ok()?;
        let skin_url = profile.skin_url?;
        self.download_and_render(uuid, &skin_url, Some(profile.slim), width, height)
            .await
    }

    async fn fetch_with_url(
        &self,
        uuid: &str,
        skin_url: &str,
        slim: bool,
        width: u32,
        height: u32,
    ) -> Option<SkinImage> {
        if let Some(cached) = self.cache_get(uuid, width, height).await {
            return Some(cached);
        }

        self.download_and_render(uuid, skin_url, Some(slim), width, height)
            .await
    }

    async fn fetch_face(&self, uuid: &str, size: u32) -> Option<Vec<u8>> {
        let profile = self.mojang.get_profile(uuid).await.ok()?;
        let skin_url = profile.skin_url?;
        let mut skin = self.download_skin(&skin_url).await?;
        skin.set_slim(profile.slim);

        let output = self.render(skin, OutputType::face(size)).await?;
        tokio::task::spawn_blocking(move || output.to_png_bytes().ok())
            .await
            .ok()
            .flatten()
    }
}
