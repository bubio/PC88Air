//! CRT monitor look for the guest screen, after Bubilator88's CRT filter.
//!
//! Bubilator88 does this in Metal shaders. Here it runs on the CPU over the
//! 640x400 guest frame before upload, so it needs no shader per renderer
//! backend and gives the same pixels on every OS. Screenshots and MCP keep
//! the unfiltered guest frame.

use crate::rows::differ;

/// Scanline gap brightness for black and white pixels; brighter ones bleed more.
const GAP_DARK: f32 = 0.55;
const GAP_BRIGHT: f32 = 0.80;
/// Phosphor glow and the warm PC-KD854-like tint.
const GLOW: f32 = 1.08;
const BLUE: f32 = 0.95;
/// Afterglow kept per frame (P22 phosphor: red slowest, blue fastest), as
/// `((16 * glow + bias) * factor) >> 16` for the bytes of a `0x00RRGGBB` pixel
/// from blue up. For every glow this equals rounding `glow * decay` with
/// decays of 0.30, 0.50 and 0.55, and vector units do it on many bytes at once.
const FADE_BIAS: [u16; 4] = [30, 25, 16, 0];
const FADE_FACTOR: [u16; 4] = [1228, 2044, 2252, 0];
/// Pixels faded together.
const BLOCK: usize = 8;
/// Pixels that are filtered or left alone together. Games often change a few
/// pixels in most rows, whose glow then fades for about ten frames, so whole
/// rows would be mostly wasted work. A row has a bit for each span in a `u64`.
const SPAN: usize = 2 * BLOCK;

/// Filter state; the afterglow carries over from one guest frame to the next.
pub(crate) struct CrtFilter {
    width: usize,
    rows: Vec<Row>,
    /// The guest frame that the glow last took light from.
    source: Vec<u32>,
    /// The glow with the vignette applied. In rows that the vignette leaves
    /// alone this is the glow itself, quantized to 8 bits per channel like
    /// Bubilator88's RGBA8 persistence texture: slow memory feels a second copy.
    output: Vec<u32>,
    /// The glow of the rows that the vignette darkens.
    corner_glow: Vec<u32>,
    vignette: Vec<f32>,
    /// Light of the colors seen so far, for even rows and for gaps.
    lights: [Box<Lights>; 2],
    /// Light of the span at hand.
    lit: [u32; SPAN],
}

struct Row {
    /// The vignette leaves the whole row alone; it darkens only the corners.
    clear: bool,
    /// Spans whose glow may still change with the same source again.
    fading: u64,
}

impl CrtFilter {
    pub(crate) fn new(width: usize, height: usize) -> Self {
        let vignette: Vec<f32> = (0..height)
            .flat_map(|y| (0..width).map(move |x| vignette(x, y, width, height)))
            .collect();
        assert!(width.div_ceil(SPAN) <= u64::BITS as usize);
        let rows = vignette
            .chunks_exact(width)
            .map(|row| Row {
                clear: row.iter().all(|&shade| shade == 1.0),
                fading: u64::MAX,
            })
            .collect();
        Self {
            width,
            rows,
            source: vec![0; width * height],
            output: vec![0; width * height],
            corner_glow: vec![0; width * height],
            vignette,
            lights: [false, true].map(|gap| Box::new(Lights::new(gap))),
            lit: [0; SPAN],
        }
    }

    /// Forgets the afterglow, so turning the filter on shows no stale ghost.
    pub(crate) fn reset(&mut self) {
        self.output.fill(0);
        self.corner_glow.fill(0);
        for row in &mut self.rows {
            row.fading = u64::MAX;
        }
    }

    /// Filters one `0x00RRGGBB` frame of the size given to [`CrtFilter::new`]
    /// and marks which rows of the result are `changed`.
    ///
    /// The guest frame is always 400 rows with 200-line modes doubled, so
    /// every odd row is a scanline gap, as in Bubilator88 for both modes.
    pub(crate) fn apply(&mut self, pixels: &[u32], changed: &mut [bool]) {
        let width = self.width;
        let rows = pixels
            .chunks_exact(width)
            .zip(self.source.chunks_exact_mut(width))
            .zip(self.output.chunks_exact_mut(width))
            .zip(self.corner_glow.chunks_exact_mut(width))
            .zip(self.vignette.chunks_exact(width))
            .zip(&mut self.rows)
            .zip(changed);
        for (y, ((((((pixels, source), output), corner_glow), vignette), row), changed)) in
            rows.enumerate()
        {
            let mut active = std::mem::take(&mut row.fading);
            if differ(source, pixels) {
                let spans = source.chunks_mut(SPAN).zip(pixels.chunks(SPAN));
                for (index, (source, pixels)) in spans.enumerate() {
                    if differ(source, pixels) {
                        source.copy_from_slice(pixels);
                        active |= 1 << index;
                    }
                }
            }
            let lights = &mut self.lights[y % 2];
            while active != 0 {
                let index = active.trailing_zeros() as usize;
                active &= active - 1;
                let start = index * SPAN;
                if start >= width {
                    break;
                }
                let span = start..width.min(start + SPAN);
                let lit = &mut self.lit[..span.len()];
                lights.look_up(&pixels[span.clone()], lit);
                let output = &mut output[span.clone()];
                if row.clear {
                    row.fading |= u64::from(fade(output, lit)) << index;
                    continue;
                }
                let glow = &mut corner_glow[span.clone()];
                if fade(glow, lit) {
                    row.fading |= 1 << index;
                    for ((output, &glow), &shade) in
                        output.iter_mut().zip(&*glow).zip(&vignette[span])
                    {
                        *output = if shade == 1.0 {
                            glow
                        } else {
                            darken(glow, shade)
                        };
                    }
                }
            }
            *changed = row.fading != 0;
        }
    }

    /// The picture after the last [`CrtFilter::apply`], as `0x00RRGGBB`.
    pub(crate) fn output(&self) -> &[u32] {
        &self.output
    }
}

/// Lets the glow of a span fade for one frame, but not below the light it gets.
/// Returns whether any of it changed.
fn fade(glow: &mut [u32], lit: &[u32]) -> bool {
    let (blocks, rest) = glow.as_chunks_mut::<BLOCK>();
    let (lit_blocks, lit_rest) = lit.as_chunks::<BLOCK>();
    let mut changed = 0;
    for (glow, lit) in blocks.iter_mut().zip(lit_blocks) {
        changed |= fade_block(glow, lit);
    }
    for (glow, lit) in rest.iter_mut().zip(lit_rest) {
        let mut block = [*glow; BLOCK];
        changed |= fade_block(&mut block, &[*lit; BLOCK]);
        *glow = block[0];
    }
    changed != 0
}

#[inline(always)]
fn fade_block(glow: &mut [u32; BLOCK], lit: &[u32; BLOCK]) -> u32 {
    let old = *glow;
    let mut bytes = [[0; 4]; BLOCK];
    for ((bytes, glow), lit) in bytes.iter_mut().zip(old).zip(lit) {
        let (glow, lit) = (glow.to_le_bytes(), lit.to_le_bytes());
        for channel in 0..4 {
            let scaled = u16::from(glow[channel]) * 16 + FADE_BIAS[channel];
            let faded = (u32::from(scaled) * u32::from(FADE_FACTOR[channel])) >> 16;
            bytes[channel] = lit[channel].max(faded as u8);
        }
    }
    *glow = bytes.map(u32::from_le_bytes);
    old.iter()
        .zip(glow)
        .fold(0, |changed, (old, new)| changed | (old ^ *new))
}

/// One corner pixel behind the vignette.
fn darken(glow: u32, shade: f32) -> u32 {
    let shaded = glow
        .to_be_bytes()
        .map(|channel| unorm(f32::from(channel) / 255.0 * shade));
    u32::from_be_bytes(shaded)
}

/// Remembers [`emitted`] by color.
///
/// The guest's 512 colors have 3 bits per channel, whose top bits all differ,
/// so each has an entry of its own. Any other color takes over an entry.
struct Lights {
    gap: bool,
    /// Color and light; every entry holds a valid pair from the start.
    entries: [(u32, u32); 512],
}

impl Lights {
    fn new(gap: bool) -> Self {
        Self {
            gap,
            entries: [(0, emitted(0, gap)); 512],
        }
    }

    fn look_up(&mut self, pixels: &[u32], lit: &mut [u32]) {
        for (&pixel, lit) in pixels.iter().zip(lit) {
            let index = pixel >> 15 & 0x1c0 | pixel >> 10 & 0x38 | pixel >> 5 & 7;
            let entry = &mut self.entries[index as usize];
            if entry.0 != pixel {
                *entry = (pixel, emitted(pixel, self.gap));
            }
            *lit = entry.1;
        }
    }
}

/// Light that a `0x00RRGGBB` pixel gives off, before afterglow and vignette.
fn emitted(pixel: u32, gap: bool) -> u32 {
    let [_, red, green, blue] = pixel.to_be_bytes();
    let mut color = [red, green, blue].map(|channel| f32::from(channel) / 255.0);
    if gap {
        let luma = 0.299 * color[0] + 0.587 * color[1] + 0.114 * color[2];
        let level = GAP_DARK + (GAP_BRIGHT - GAP_DARK) * luma;
        color = color.map(|channel| channel * level);
    }
    color = color.map(|channel| channel * GLOW);
    color[2] *= BLUE;
    let [red, green, blue] = color.map(unorm);
    u32::from_be_bytes([0, red, green, blue])
}

/// Mild corner darkening, sampled at the texel center.
fn vignette(x: usize, y: usize, width: usize, height: usize) -> f32 {
    let u = (x as f32 + 0.5) / width as f32 * 2.0 - 1.0;
    let v = (y as f32 + 0.5) / height as f32 * 2.0 - 1.0;
    1.0 - smoothstep(1.2, 2.0, u.hypot(v))
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Clamps to 0..=1 and rounds to 8 bits, as a GPU stores a unorm channel.
fn unorm(value: f32) -> u8 {
    let scaled = value.clamp(0.0, 1.0) * 255.0;
    // Same result as `f32::round`, which is a library call on x86 without SSE4.1.
    let whole = scaled as i32;
    (whole + i32::from(scaled - whole as f32 >= 0.5)) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHITE: u32 = 0x00ff_ffff;
    const GRAY: u32 = 0x0080_8080;
    /// Afterglow kept per frame, for red, green and blue.
    const DECAY: [f32; 3] = [0.55, 0.50, 0.30];

    fn center(filter: &mut CrtFilter, frame: &[u32], row: usize) -> u32 {
        filter.apply(frame, &mut [false; 4]);
        filter.output()[row * 4 + 2]
    }

    /// The filter written out per pixel, without its shortcuts.
    fn reference(glow: &mut [[u8; 3]], pixels: &[u32], width: usize, height: usize) -> Vec<u32> {
        let unorm = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
        let mut output = Vec::with_capacity(pixels.len());
        for (index, (&pixel, glow)) in pixels.iter().zip(glow).enumerate() {
            let (x, y) = (index % width, index / width);
            let [_, red, green, blue] = pixel.to_be_bytes();
            let mut color = [red, green, blue].map(|channel| f32::from(channel) / 255.0);
            if y % 2 == 1 {
                let luma = 0.299 * color[0] + 0.587 * color[1] + 0.114 * color[2];
                let level = GAP_DARK + (GAP_BRIGHT - GAP_DARK) * luma;
                color = color.map(|channel| channel * level);
            }
            color = color.map(|channel| channel * GLOW);
            color[2] *= BLUE;
            let mut shown = [0; 3];
            for channel in 0..3 {
                let decayed = f32::from(glow[channel]) / 255.0 * DECAY[channel];
                glow[channel] = unorm(color[channel].max(decayed));
                shown[channel] =
                    unorm(f32::from(glow[channel]) / 255.0 * vignette(x, y, width, height));
            }
            output.push(u32::from_be_bytes([0, shown[0], shown[1], shown[2]]));
        }
        output
    }

    #[test]
    fn frames_match_the_filter_written_out_per_pixel() {
        const SIZE: (usize, usize) = (160, 100);
        let mut filter = CrtFilter::new(SIZE.0, SIZE.1);
        let mut glow = vec![[0; 3]; SIZE.0 * SIZE.1];
        let mut state = 1u32;
        let mut pixels = Vec::new();
        let mut shown = vec![0; SIZE.0 * SIZE.1];
        for frame in 0..60 {
            let mut color = 0;
            let next: Vec<u32> = (0..SIZE.0 * SIZE.1)
                .map(|_| {
                    state ^= state << 13;
                    state ^= state >> 17;
                    state ^= state << 5;
                    match frame % 20 {
                        0 => color = state & WHITE,
                        // Runs of one color, as in most guest pictures.
                        1 if state >> 29 == 0 => color = state & WHITE,
                        1 => {}
                        // Black frames leave only the afterglow.
                        2..=6 => color = 0,
                        7 => color = state & WHITE,
                        _ => {}
                    }
                    color
                })
                .collect();
            // The rest repeat one picture until the glow has settled.
            if frame % 20 <= 7 {
                pixels = next;
            } else if frame % 20 == 14 {
                // A few scattered pixels change while the others stay settled.
                for (pixel, next) in pixels.iter_mut().zip(next).step_by(397) {
                    *pixel ^= next ^ GRAY;
                }
            }
            let expected = reference(&mut glow, &pixels, SIZE.0, SIZE.1);
            let mut changed = [true; SIZE.1];
            filter.apply(&pixels, &mut changed);
            assert!(filter.output() == expected, "frame {frame} differs");
            for (y, expected) in expected.as_chunks::<{ SIZE.0 }>().0.iter().enumerate() {
                let before = &shown[y * SIZE.0..][..SIZE.0];
                assert_eq!(changed[y], before != expected, "frame {frame} row {y}");
            }
            shown = expected;
        }
    }

    #[test]
    fn unorm_rounds_like_f32_round() {
        // Every representable value from 0 to 1 is too many; step through them.
        for bits in (0..=1.0f32.to_bits()).step_by(997) {
            let value = f32::from_bits(bits);
            assert_eq!(unorm(value), (value * 255.0).round() as u8, "{value}");
        }
    }

    #[test]
    fn odd_rows_are_darker_than_even_rows() {
        let mut filter = CrtFilter::new(4, 4);
        let frame = [GRAY; 16];
        filter.apply(&frame, &mut [false; 4]);
        let output = filter.output();
        assert!(output[4 + 1] & 0xff < output[1] & 0xff);
    }

    #[test]
    fn glow_brightens_and_warms_a_line() {
        let mut filter = CrtFilter::new(4, 4);
        assert_eq!(center(&mut filter, &[GRAY; 16], 0), 0x008a_8a83);
    }

    #[test]
    fn afterglow_fades_red_slowest() {
        let mut filter = CrtFilter::new(4, 4);
        filter.apply(&[GRAY; 16], &mut [false; 4]);
        assert_eq!(center(&mut filter, &[0; 16], 0), 0x004c_4527);
    }

    #[test]
    fn reset_drops_the_afterglow() {
        let mut filter = CrtFilter::new(4, 4);
        filter.apply(&[WHITE; 16], &mut [false; 4]);
        filter.reset();
        assert_eq!(center(&mut filter, &[0; 16], 0), 0);
    }

    #[test]
    fn vignette_darkens_only_the_corners() {
        assert!(vignette(0, 0, 640, 400) < 1.0 && vignette(320, 0, 640, 400) == 1.0);
    }
}
