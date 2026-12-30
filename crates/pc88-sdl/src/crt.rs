//! CRT monitor look for the guest screen, after Bubilator88's CRT filter.
//!
//! Bubilator88 does this in Metal shaders. Here it runs on the CPU over the
//! 640x400 guest frame before upload, so it needs no shader per renderer
//! backend and gives the same pixels on every OS. Screenshots and MCP keep
//! the unfiltered guest frame.

/// Scanline gap brightness for black and white pixels; brighter ones bleed more.
const GAP_DARK: f32 = 0.55;
const GAP_BRIGHT: f32 = 0.80;
/// Phosphor glow and the warm PC-KD854-like tint.
const GLOW: f32 = 1.08;
const BLUE: f32 = 0.95;
/// Afterglow kept per frame (P22 phosphor: red slowest, blue fastest).
const DECAY: [f32; 3] = [0.55, 0.50, 0.30];

/// Filter state; the afterglow carries over from one guest frame to the next.
pub(crate) struct CrtFilter {
    width: usize,
    /// Glow before the vignette, quantized to 8 bits per channel like
    /// Bubilator88's RGBA8 persistence texture.
    persistence: Vec<[u8; 3]>,
    /// The glow one frame later, by channel and present value.
    faded: [[u8; 256]; 3],
    vignette: Vec<f32>,
    output: Vec<u32>,
}

impl CrtFilter {
    pub(crate) fn new(width: usize, height: usize) -> Self {
        let vignette = (0..height)
            .flat_map(|y| (0..width).map(move |x| vignette(x, y, width, height)))
            .collect();
        Self {
            width,
            persistence: vec![[0; 3]; width * height],
            faded: DECAY
                .map(|decay| std::array::from_fn(|glow| unorm(glow as f32 / 255.0 * decay))),
            vignette,
            output: vec![0; width * height],
        }
    }

    /// Forgets the afterglow, so turning the filter on shows no stale ghost.
    pub(crate) fn reset(&mut self) {
        self.persistence.fill([0; 3]);
    }

    /// Filters one `0x00RRGGBB` frame of the size given to [`CrtFilter::new`].
    ///
    /// The guest frame is always 400 rows with 200-line modes doubled, so
    /// every odd row is a scanline gap, as in Bubilator88 for both modes.
    pub(crate) fn apply(&mut self, pixels: &[u32]) -> &[u32] {
        let rows = pixels
            .chunks_exact(self.width)
            .zip(self.persistence.chunks_exact_mut(self.width))
            .zip(self.vignette.chunks_exact(self.width))
            .zip(self.output.chunks_exact_mut(self.width));
        for (y, (((source, glow), vignette), output)) in rows.enumerate() {
            let gap = y % 2 == 1;
            // Neighbouring pixels mostly share a color, so each run computes
            // its light once.
            let mut run = 0;
            let mut lit = emitted(run, gap);
            for (((&pixel, glow), &vignette), output) in
                source.iter().zip(glow).zip(vignette).zip(output)
            {
                if pixel != run {
                    run = pixel;
                    lit = emitted(pixel, gap);
                }
                for ((glow, lit), faded) in glow.iter_mut().zip(lit).zip(&self.faded) {
                    *glow = lit.max(faded[usize::from(*glow)]);
                }
                // Only the corners are darkened.
                let [red, green, blue] = if vignette == 1.0 {
                    *glow
                } else {
                    glow.map(|channel| unorm(f32::from(channel) / 255.0 * vignette))
                };
                *output = u32::from_be_bytes([0, red, green, blue]);
            }
        }
        &self.output
    }
}

/// Light that a `0x00RRGGBB` pixel gives off, before afterglow and vignette.
fn emitted(pixel: u32, gap: bool) -> [u8; 3] {
    let [_, red, green, blue] = pixel.to_be_bytes();
    let mut color = [red, green, blue].map(|channel| f32::from(channel) / 255.0);
    if gap {
        let luma = 0.299 * color[0] + 0.587 * color[1] + 0.114 * color[2];
        let level = GAP_DARK + (GAP_BRIGHT - GAP_DARK) * luma;
        color = color.map(|channel| channel * level);
    }
    color = color.map(|channel| channel * GLOW);
    color[2] *= BLUE;
    color.map(unorm)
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

    fn center(filter: &mut CrtFilter, frame: &[u32], row: usize) -> u32 {
        filter.apply(frame)[row * 4 + 2]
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
        for frame in 0..24 {
            let mut color = 0;
            let pixels: Vec<u32> = (0..SIZE.0 * SIZE.1)
                .map(|_| {
                    state ^= state << 13;
                    state ^= state >> 17;
                    state ^= state << 5;
                    match frame % 4 {
                        0 => color = state & WHITE,
                        // Runs of one color, as in most guest pictures.
                        1 if state >> 29 == 0 => color = state & WHITE,
                        1 => {}
                        // Black frames leave only the afterglow.
                        _ => color = 0,
                    }
                    color
                })
                .collect();
            let expected = reference(&mut glow, &pixels, SIZE.0, SIZE.1);
            assert!(filter.apply(&pixels) == expected, "frame {frame} differs");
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
        let output = filter.apply(&frame).to_vec();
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
        filter.apply(&[GRAY; 16]);
        assert_eq!(center(&mut filter, &[0; 16], 0), 0x004c_4527);
    }

    #[test]
    fn reset_drops_the_afterglow() {
        let mut filter = CrtFilter::new(4, 4);
        filter.apply(&[WHITE; 16]);
        filter.reset();
        assert_eq!(center(&mut filter, &[0; 16], 0), 0);
    }

    #[test]
    fn vignette_darkens_only_the_corners() {
        assert!(vignette(0, 0, 640, 400) < 1.0 && vignette(320, 0, 640, 400) == 1.0);
    }
}
