//! 图像解码、反相灰度 Mask 合成（含异尺越界保护）与精准 RGBA 字节计账 LRU 缓存
//!
//! 严格遵守师父架构红线 #3：
//! - LCSE ver1.0 全盘 Mask 极性经实证为反相灰度：`alpha = 255 - gray`（黑 `0` 不透明，白 `255` 全透）；
//! - `_RCMENUCHIP` (`540×560`) + `_RCMENUCHIPMSK` (`819×626`) 等异尺组合强制按 `min(src_w, mask_w)` / `min(src_h, mask_h)` 左上角对齐并执行越界保护（超出部分回退不透明 `255`），严禁 panic；
//! - 纹理 LRU 缓存严格按**解压后 RGBA（`width × height × 4` 字节）**精确计账，默认上限 **128 MiB**；
//! - 提供 `purge_inactive` 与 `clear` 接口，供 iOS 切后台主动释放缓冲防范 3GB Jetsam 查杀。

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Cursor;
use std::sync::Arc;

use png::{ColorType, Decoder, Transformations};

use crate::vfs::Vfs;
use crate::{LcseError, Result};

/// 默认纹理 LRU 内存上限：128 MiB（按解压后 RGBA `W×H×4` 精确计账）
pub const DEFAULT_TEXTURE_LRU_MAX_BYTES: usize = 128 * 1024 * 1024;

/// 扁平 RGBA8 图像缓冲
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    /// 行优先紧密排列的 RGBA8 像素，`len == width * height * 4`
    pub pixels: Vec<u8>,
}

impl RgbaImage {
    /// 精确解压后字节数（`W × H × 4`）
    #[inline]
    pub fn byte_len(&self) -> usize {
        (self.width as usize)
            .saturating_mul(self.height as usize)
            .saturating_mul(4)
    }

    /// 读取指定坐标像素 `(r, g, b, a)`
    #[inline]
    pub fn get_pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        Some([
            self.pixels[idx],
            self.pixels[idx + 1],
            self.pixels[idx + 2],
            self.pixels[idx + 3],
        ])
    }
}

/// 8-bit 灰度 Mask 缓冲
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrayImage {
    pub width: u32,
    pub height: u32,
    /// 行优先 8-bit 灰度值，`len == width * height`
    pub luma: Vec<u8>,
}

impl GrayImage {
    /// 读取指定坐标灰度值
    #[inline]
    pub fn get_luma(&self, x: u32, y: u32) -> Option<u8> {
        if x >= self.width || y >= self.height {
            return None;
        }
        Some(self.luma[(y as usize) * (self.width as usize) + (x as usize)])
    }
}

/// 将 PNG 原始字节解码为扁平 RGBA8 图像
pub fn decode_png_rgba(name: &str, raw: &[u8]) -> Result<RgbaImage> {
    let mut decoder = Decoder::new(Cursor::new(raw));
    decoder.set_transformations(Transformations::EXPAND | Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|e| LcseError::ImageDecode {
            name: name.to_string(),
            reason: e.to_string(),
        })?;

    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| LcseError::ImageDecode {
            name: name.to_string(),
            reason: e.to_string(),
        })?;
    let bytes = &buf[..info.buffer_size()];
    let w = info.width;
    let h = info.height;
    let pixel_count = (w as usize).saturating_mul(h as usize);

    let pixels = match info.color_type {
        ColorType::Rgba => bytes.to_vec(),
        ColorType::Rgb => {
            let mut out = Vec::with_capacity(pixel_count * 4);
            for &[r, g, b] in bytes.as_chunks::<3>().0 {
                out.extend_from_slice(&[r, g, b, 255]);
            }
            out
        }
        ColorType::Grayscale => {
            let mut out = Vec::with_capacity(pixel_count * 4);
            for &g in bytes {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity(pixel_count * 4);
            for &[g, a] in bytes.as_chunks::<2>().0 {
                out.extend_from_slice(&[g, g, g, a]);
            }
            out
        }
        ColorType::Indexed => {
            return Err(LcseError::ImageDecode {
                name: name.to_string(),
                reason: "EXPAND 转换后不应残留 Indexed 色彩类型".into(),
            });
        }
    };

    if pixels.len() != pixel_count * 4 {
        return Err(LcseError::ImageDecode {
            name: name.to_string(),
            reason: format!(
                "解码后 RGBA 长度异常: expected={}, actual={}",
                pixel_count * 4,
                pixels.len()
            ),
        });
    }

    Ok(RgbaImage {
        width: w,
        height: h,
        pixels,
    })
}

/// 将 PNG 原始字节解码为 8-bit 灰度 Mask（兼容 RGB/RGBA/Gray PNG）
pub fn decode_png_gray(name: &str, raw: &[u8]) -> Result<GrayImage> {
    let rgba = decode_png_rgba(name, raw)?;
    let pixel_count = (rgba.width as usize).saturating_mul(rgba.height as usize);
    let mut luma = Vec::with_capacity(pixel_count);
    for &[r, g, b, _] in rgba.pixels.as_chunks::<4>().0 {
        // 原盘灰度 Mask 均为 R==G==B，若存在细微差异则按 BT.601 近似取亮度
        let l = if r == g && g == b {
            r
        } else {
            ((u16::from(r) * 77 + u16::from(g) * 150 + u16::from(b) * 29) >> 8) as u8
        };
        luma.push(l);
    }
    Ok(GrayImage {
        width: rgba.width,
        height: rgba.height,
        luma,
    })
}

/// 异尺安全合成报告（用于诊断与测试核验）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaskCompositeMeta {
    pub base_width: u32,
    pub base_height: u32,
    pub mask_width: u32,
    pub mask_height: u32,
    pub applied_width: u32,
    pub applied_height: u32,
    pub was_mismatched_size: bool,
}

/// 将反相灰度 Mask（`alpha = 255 - gray`）合成到 RGBA 图像上
///
/// 异尺越界保护策略：
/// - 左上角 `(0, 0)` 对齐，仅覆盖 `min(base_w, mask_w) × min(base_h, mask_h)` 区域；
/// - 若 Mask 小于 Base，超出区域回退为不透明 `255`；
/// - 若 Mask 大于 Base（例如 `_RCMENUCHIP` `540×560` + `_RCMENUCHIPMSK` `819×626`），安全裁切左上角不越界。
pub fn apply_inverted_mask(base: &mut RgbaImage, mask: &GrayImage) -> MaskCompositeMeta {
    let apply_w = base.width.min(mask.width) as usize;
    let apply_h = base.height.min(mask.height) as usize;
    let base_w = base.width as usize;
    let mask_w = mask.width as usize;
    let was_mismatched = base.width != mask.width || base.height != mask.height;

    // 若 Mask 尺寸小于 Base，先确保整体 alpha 默认回退 255
    if mask.width < base.width || mask.height < base.height {
        for px in base.pixels.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
    }

    for y in 0..apply_h {
        let base_row = y * base_w * 4;
        let mask_row = y * mask_w;
        for x in 0..apply_w {
            let gray = mask.luma[mask_row + x];
            base.pixels[base_row + x * 4 + 3] = 255u8.saturating_sub(gray);
        }
    }

    MaskCompositeMeta {
        base_width: base.width,
        base_height: base.height,
        mask_width: mask.width,
        mask_height: mask.height,
        applied_width: apply_w as u32,
        applied_height: apply_h as u32,
        was_mismatched_size: was_mismatched,
    }
}

/// 从 VFS 读取并预合成指定 `(rgb_name, optional_mask_name)` 为扁平 RGBA8 图像
pub fn load_composited_image(
    vfs: &Vfs,
    rgb_name: &str,
    mask_name: Option<&str>,
) -> Result<(RgbaImage, Option<MaskCompositeMeta>)> {
    let rgb_raw = vfs.read_image_raw(rgb_name)?;
    let mut base = decode_png_rgba(rgb_name, &rgb_raw)?;
    let meta = if let Some(mname) = mask_name {
        let mask_raw = vfs.read_image_raw(mname)?;
        let mask = decode_png_gray(mname, &mask_raw)?;
        Some(apply_inverted_mask(&mut base, &mask))
    } else {
        None
    };
    Ok((base, meta))
}

/// 纹理缓存键：归一化小写 `(rgb_name, optional_mask_name)`
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TextureCacheKey {
    pub rgb_name: String,
    pub mask_name: Option<String>,
}

impl TextureCacheKey {
    pub fn new(rgb_name: &str, mask_name: Option<&str>) -> Self {
        Self {
            rgb_name: rgb_name.to_ascii_lowercase(),
            mask_name: mask_name.map(|s| s.to_ascii_lowercase()),
        }
    }
}

/// 按解压后 RGBA（`W×H×4`）精确计账的纹理 LRU 缓存
pub struct TextureLruCache {
    max_bytes: usize,
    current_bytes: usize,
    entries: HashMap<TextureCacheKey, Arc<RgbaImage>>,
    /// 访问序队列（队尾最新，队首最旧）
    order: VecDeque<TextureCacheKey>,
    hits: u64,
    misses: u64,
    evictions: u64,
}

impl Default for TextureLruCache {
    fn default() -> Self {
        Self::new(DEFAULT_TEXTURE_LRU_MAX_BYTES)
    }
}

impl TextureLruCache {
    /// 创建指定字节上限的纹理 LRU 缓存（推荐 128 MiB）
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            current_bytes: 0,
            entries: HashMap::new(),
            order: VecDeque::new(),
            hits: 0,
            misses: 0,
            evictions: 0,
        }
    }

    /// 获取或从 VFS 解码合成并缓存（严格受 `max_bytes` 约束）
    pub fn get_or_load(
        &mut self,
        vfs: &Vfs,
        rgb_name: &str,
        mask_name: Option<&str>,
    ) -> Result<Arc<RgbaImage>> {
        let key = TextureCacheKey::new(rgb_name, mask_name);
        if let Some(existing) = self.get_cached(&key) {
            return Ok(existing);
        }
        self.misses += 1;
        let (img, _) = load_composited_image(vfs, rgb_name, mask_name)?;
        let arc = Arc::new(img);
        self.insert(key, Arc::clone(&arc));
        Ok(arc)
    }

    /// 命中查询并更新 LRU 热度
    pub fn get_cached(&mut self, key: &TextureCacheKey) -> Option<Arc<RgbaImage>> {
        let img = self.entries.get(key).cloned()?;
        self.hits += 1;
        self.touch(key);
        Some(img)
    }

    /// 插入一条解压后的 RGBA 图像，必要时按 LRU 淘汰最久未用项
    pub fn insert(&mut self, key: TextureCacheKey, image: Arc<RgbaImage>) {
        let incoming = image.byte_len();

        // 若单张图像本身超出上限，依然允许返回给调用方，但不常驻缓存以免破坏水位红线
        if incoming > self.max_bytes {
            return;
        }

        // 若同键已存在，先扣除旧字节
        if let Some(old) = self.entries.remove(&key) {
            self.current_bytes = self.current_bytes.saturating_sub(old.byte_len());
            self.remove_from_order(&key);
        }

        // 淘汰最旧条目直到满足精确 RGBA 水位
        while self.current_bytes.saturating_add(incoming) > self.max_bytes {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest) {
                self.current_bytes = self.current_bytes.saturating_sub(removed.byte_len());
                self.evictions += 1;
            }
        }

        self.current_bytes = self.current_bytes.saturating_add(incoming);
        self.entries.insert(key.clone(), image);
        self.order.push_back(key);
    }

    /// 切后台保活：仅保留当前活跃舞台键集合，立刻排空其余全部纹理缓冲
    pub fn purge_inactive(&mut self, active_keys: &HashSet<TextureCacheKey>) -> usize {
        let before = self.current_bytes;
        self.entries.retain(|k, v| {
            if active_keys.contains(k) {
                true
            } else {
                self.current_bytes = self.current_bytes.saturating_sub(v.byte_len());
                self.evictions += 1;
                false
            }
        });
        self.order.retain(|k| self.entries.contains_key(k));
        before.saturating_sub(self.current_bytes)
    }

    /// 彻底清空缓存（如切场景或收到系统低内存告警）
    pub fn clear(&mut self) -> usize {
        let freed = self.current_bytes;
        self.entries.clear();
        self.order.clear();
        self.current_bytes = 0;
        freed
    }

    /// 当前精确常驻 RGBA 字节数
    pub fn current_bytes(&self) -> usize {
        self.current_bytes
    }

    /// 上限字节数
    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// 当前缓存条目数
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 是否为空
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 统计信息 `(hits, misses, evictions)`
    pub fn stats(&self) -> (u64, u64, u64) {
        (self.hits, self.misses, self.evictions)
    }

    fn touch(&mut self, key: &TextureCacheKey) {
        self.remove_from_order(key);
        self.order.push_back(key.clone());
    }

    fn remove_from_order(&mut self, key: &TextureCacheKey) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inverted_mask_handles_oversized_and_undersized_safely() {
        // 情况 1：Mask 比 Base 大（模拟 _RCMENUCHIP 540x560 + _RCMENUCHIPMSK 819x626）
        let mut base = RgbaImage {
            width: 4,
            height: 3,
            pixels: [100, 150, 200, 255].repeat(12),
        };
        let mask = GrayImage {
            width: 8,
            height: 6,
            luma: vec![0u8; 48], // 全黑 = 全不透明 (255 - 0 = 255)
        };
        let meta = apply_inverted_mask(&mut base, &mask);
        assert!(meta.was_mismatched_size);
        assert_eq!((meta.applied_width, meta.applied_height), (4, 3));
        assert_eq!(base.get_pixel(3, 2), Some([100, 150, 200, 255]));

        // 情况 2：Mask 比 Base 小（超出区域回退不透明 255，覆盖区域按 255 - gray）
        let small_mask = GrayImage {
            width: 2,
            height: 2,
            luma: vec![255, 100, 50, 0],
        };
        let meta2 = apply_inverted_mask(&mut base, &small_mask);
        assert!(meta2.was_mismatched_size);
        assert_eq!(base.get_pixel(0, 0).unwrap()[3], 0); // 255 - 255
        assert_eq!(base.get_pixel(1, 0).unwrap()[3], 155); // 255 - 100
        assert_eq!(base.get_pixel(0, 1).unwrap()[3], 205); // 255 - 50
        assert_eq!(base.get_pixel(1, 1).unwrap()[3], 255); // 255 - 0
        assert_eq!(base.get_pixel(3, 2).unwrap()[3], 255); // 越界保护回退 255
    }

    #[test]
    fn texture_lru_enforces_exact_rgba_budget_and_background_purge() {
        // 每张 10x10 RGBA = 400 B，上限设为 800 B（最多容纳 2 张）
        let mut cache = TextureLruCache::new(800);
        let mk = |fill: u8| {
            Arc::new(RgbaImage {
                width: 10,
                height: 10,
                pixels: vec![fill; 400],
            })
        };
        let k1 = TextureCacheKey::new("bg1", None);
        let k2 = TextureCacheKey::new("bg2", None);
        let k3 = TextureCacheKey::new("bg3", None);

        cache.insert(k1.clone(), mk(1));
        cache.insert(k2.clone(), mk(2));
        assert_eq!(cache.current_bytes(), 800);
        assert_eq!(cache.len(), 2);

        // 刷新 k1 热度，再插入 k3，应淘汰最旧的 k2
        assert!(cache.get_cached(&k1).is_some());
        cache.insert(k3.clone(), mk(3));
        assert_eq!(cache.current_bytes(), 800);
        assert!(cache.get_cached(&k1).is_some());
        assert!(cache.get_cached(&k2).is_none());
        assert!(cache.get_cached(&k3).is_some());

        // 切后台仅保留 k3
        let mut active = HashSet::new();
        active.insert(k3.clone());
        let freed = cache.purge_inactive(&active);
        assert_eq!(freed, 400);
        assert_eq!(cache.current_bytes(), 400);
        assert_eq!(cache.len(), 1);
    }
}
