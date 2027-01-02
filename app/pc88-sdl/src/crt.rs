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
/// Afterglow kept per frame (P22 phosphor: red slowest, blue fastest), as the
/// bias and factor in `((16 * glow + bias) * factor) >> 16`. For every glow
/// this equals rounding `glow * decay` with decays of 0.55, 0.50 and 0.30.
const FADE_RED: (u16, u16) = (16, 2252);
const FADE_GREEN: (u16, u16) = (25, 2044);
const FADE_BLUE: (u16, u16) = (30, 1228);
/// Pixels that are filtered or left alone together. Games often change a few
/// pixels in most rows, whose glow then fades for about ten frames, so whole
/// rows would be mostly wasted work. A row has a bit for each span in a `u64`.
const SPAN: usize = 16;

/// Two workers and the renderer leave a core for emulation on the Zero 2 W.
const BANDS: usize = 3;

/// Filter state; the afterglow carries over from one guest frame to the next.
pub(crate) struct CrtFilter {
    width: usize,
    bands: [Band; BANDS],
    can_split: bool,
    /// The glow with the vignette applied. In spans that the vignette leaves
    /// alone this is the glow itself, quantized to 8 bits per channel like
    /// Bubilator88's RGBA8 persistence texture: slow memory feels a second copy.
    output: Vec<u32>,
}

// The bands have independent glow and color caches. Only the final
// texture has to be contiguous for SDL.
struct Band {
    rows: Vec<Row>,
    /// Emitted light of the last input, reused while only the afterglow changes.
    light: Vec<u32>,
    /// Only the darkened spans need a separate glow buffer.
    corners: Vec<Corner>,
    /// Light of the colors seen so far, for even rows and for gaps.
    lights: [Box<Lights>; 2],
}

struct Corner {
    glow: [u32; SPAN],
    factors: [u32; SPAN],
}

struct Row {
    /// The spans between the two corners use the output as their glow buffer.
    clear: std::ops::Range<usize>,
    offset: usize,
    /// Spans whose glow may still change with the same source again.
    fading: u64,
}

impl CrtFilter {
    pub(crate) fn new(width: usize, height: usize) -> Self {
        assert!(width.is_multiple_of(SPAN) && width / SPAN <= u64::BITS as usize);
        // Start all bands on an even row to preserve scanline parity.
        let rows = height.div_ceil(2 * BANDS) * 2;
        Self {
            width,
            can_split: std::thread::available_parallelism().is_ok_and(|n| n.get() >= BANDS),
            bands: std::array::from_fn(|i| {
                let range = (i * rows).min(height)..((i + 1) * rows).min(height);
                Band::new(width, height, range)
            }),
            output: vec![0; width * height],
        }
    }

    /// Filters one `0x00RRGGBB` frame of the size given to [`CrtFilter::new`]
    /// replacing the possible input changes in `changed` with output changes.
    ///
    /// The guest frame is always 400 rows with 200-line modes doubled, so
    /// every odd row is a scanline gap, as in Bubilator88 for both modes.
    pub(crate) fn apply(&mut self, pixels: &[u32], previous: Option<&[u32]>, changed: &mut [bool]) {
        let width = self.width;
        let rows = self.bands[0].rows.len();
        let fresh = previous.is_none();
        let source = previous.unwrap_or(pixels);
        let parallel = self.can_split && (fresh || self.busy(pixels, source, changed));
        let size = width * rows;
        let mut jobs = self
            .bands
            .iter_mut()
            .zip(pixels.chunks(size))
            .zip(source.chunks(size))
            .zip(self.output.chunks_mut(size))
            .zip(changed.chunks_mut(rows))
            .map(|((((band, pixels), source), output), changed)| {
                move || band.apply(width, fresh, pixels, source, output, changed)
            });
        if parallel && jobs.len() == BANDS {
            let mut tasks = std::array::from_fn::<_, BANDS, _>(|_| jobs.next().unwrap());
            let (local, workers) = tasks.split_last_mut().unwrap();
            // A failed spawn leaves that band for the renderer after the join.
            let started = std::thread::scope(|scope| {
                let mut started = 0;
                for job in &mut *workers {
                    if std::thread::Builder::new()
                        .spawn_scoped(scope, job)
                        .is_err()
                    {
                        break;
                    }
                    started += 1;
                }
                local();
                started
            });
            for job in &mut workers[started..] {
                job();
            }
        } else {
            for mut job in jobs {
                job();
            }
        }
    }

    // Sample the work, never the output. On a 640x400 frame, 48 of 144
    // samples means roughly a third of the spans need filtering.
    fn busy(&self, pixels: &[u32], source: &[u32], changed: &[bool]) -> bool {
        let mut busy = 0;
        let mut y = 0;
        for band in &self.bands {
            for (i, row) in band.rows.iter().enumerate().step_by(24) {
                if !changed[y + i] && row.fading == 0 {
                    continue;
                }
                for span in (0..self.width / SPAN).step_by(5) {
                    let start = (y + i) * self.width + span * SPAN;
                    let range = start..start + SPAN;
                    if row.fading & (1 << span) != 0
                        || (changed[y + i] && differ(&pixels[range.clone()], &source[range]))
                    {
                        busy += 1;
                        if busy >= 48 {
                            return true;
                        }
                    }
                }
            }
            y += band.rows.len();
        }
        false
    }

    /// The picture after the last [`CrtFilter::apply`], as `0x00RRGGBB`.
    pub(crate) fn output(&self) -> &[u32] {
        &self.output
    }
}

impl Band {
    fn new(width: usize, height: usize, range: std::ops::Range<usize>) -> Self {
        let spans = width / SPAN;
        let mut corners = Vec::new();
        let mut rows = Vec::with_capacity(range.len());
        for y in range.clone() {
            let offset = corners.len();
            let mut clear = 0..0;
            for index in 0..spans {
                let x = index * SPAN;
                // The radial shade is lightest towards the center of the screen.
                if vignette(x, y, width, height) == 1.0
                    && vignette(x + SPAN - 1, y, width, height) == 1.0
                {
                    if clear.is_empty() {
                        clear.start = index;
                    }
                    clear.end = index + 1;
                } else {
                    corners.push(Corner {
                        glow: [0; SPAN],
                        factors: std::array::from_fn(|i| {
                            darken_factor(vignette(x + i, y, width, height))
                        }),
                    });
                }
            }
            rows.push(Row {
                clear,
                offset,
                fading: u64::MAX,
            });
        }
        Self {
            rows,
            light: vec![0; width * range.len()],
            corners,
            lights: [false, true].map(|gap| Box::new(Lights::new(gap))),
        }
    }

    fn apply(
        &mut self,
        width: usize,
        fresh: bool,
        pixels: &[u32],
        source: &[u32],
        output: &mut [u32],
        changed: &mut [bool],
    ) {
        // Testing runs of eight pays off on large repaints, but costs time
        // on sparse sprites. Keep the first 32K filtered pixels on the simple path.
        let mut processed = 0;
        let rows = pixels
            .chunks_exact(width)
            .zip(source.chunks_exact(width))
            .zip(self.light.chunks_exact_mut(width))
            .zip(output.chunks_exact_mut(width))
            .zip(&mut self.rows)
            .zip(changed);
        for (y, (((((pixels, source), light), output), row), changed)) in rows.enumerate() {
            let fading = std::mem::take(&mut row.fading);
            if !fresh && fading == 0 && (!*changed || !differ(source, pixels)) {
                *changed = false;
                continue;
            }
            let lights = &mut self.lights[y % 2];
            let (pixels, _) = pixels.as_chunks::<SPAN>();
            let (source, _) = source.as_chunks::<SPAN>();
            let (light, _) = light.as_chunks_mut::<SPAN>();
            let (output, _) = output.as_chunks_mut::<SPAN>();
            for (index, ((source, pixels), lit)) in source.iter().zip(pixels).zip(light).enumerate()
            {
                if fresh || (*changed && differ(source, pixels)) {
                    processed += 1;
                    *lit = if processed > 2048 {
                        lights.look_up_runs(pixels)
                    } else {
                        pixels.map(|p| lights.one(p))
                    };
                } else if fading >> index & 1 == 0 {
                    continue;
                }
                if row.clear.contains(&index) {
                    row.fading |= u64::from(fade(&mut output[index], lit)) << index;
                } else {
                    let skipped = if index < row.clear.start {
                        0
                    } else {
                        row.clear.len()
                    };
                    let corner = &mut self.corners[row.offset + index - skipped];
                    if fade(&mut corner.glow, lit) {
                        row.fading |= 1 << index;
                        darken(&mut output[index], &corner.glow, &corner.factors);
                    }
                }
            }
            *changed = row.fading != 0;
        }
    }
}

/// Lets the glow of a span fade for one frame, but not below the light it gets.
/// Returns whether any of it changed.
///
/// Compilers turn this into vector code because every step works on 16-bit
/// halves of the pixels: blue and red are the low bytes, green a high one.
fn fade(glow: &mut [u32; SPAN], lit: &[u32; SPAN]) -> bool {
    const HALVES: usize = 2 * SPAN;
    let halves = |pixels: &[u32; SPAN]| -> [u16; HALVES] {
        std::array::from_fn(|i| (pixels[i / 2] >> (i % 2 * 16)) as u16)
    };
    let faded = |glow: u16, (bias, factor): (u16, u16)| {
        ((u32::from(glow * 16 + bias) * u32::from(factor)) >> 16) as u16
    };
    let old = *glow;
    let (from, lit) = (halves(&old), halves(lit));
    let (mut low, mut high) = ([0; HALVES], [0; HALVES]);
    for i in 0..HALVES {
        let fade = if i % 2 == 0 { FADE_BLUE } else { FADE_RED };
        low[i] = faded(from[i] & 0xff, fade);
    }
    for i in 0..HALVES {
        // The high byte of the upper half is unused.
        let fade = if i % 2 == 0 { FADE_GREEN } else { (0, 0) };
        high[i] = faded(from[i] >> 8, fade);
    }
    for i in 0..HALVES {
        low[i] = low[i].max(lit[i] & 0xff) | high[i].max(lit[i] >> 8) << 8;
    }
    *glow = std::array::from_fn(|i| u32::from(low[2 * i]) | u32::from(low[2 * i + 1]) << 16);
    differ(&old, glow)
}

/// The factor for [`darken`] from the part of the light that comes through.
fn darken_factor(shade: f32) -> u32 {
    (shade * (1 << 24) as f32) as u32 + 2
}

/// The glow behind the vignette.
///
/// The 2 above and the 200 here settle ties: with them, this equals rounding
/// `glow * shade` in floating point for every shade of a 640x400 picture.
fn darken(output: &mut [u32; SPAN], glow: &[u32; SPAN], factors: &[u32; SPAN]) {
    const HALF: u32 = (1 << 23) - 200;
    for ((output, &glow), &factor) in output.iter_mut().zip(glow).zip(factors) {
        let channel = |shift: u32| (((glow >> shift & 0xff) * factor + HALF) >> 24) << shift;
        *output = channel(0) | channel(8) | channel(16);
    }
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

    fn look_up_runs(&mut self, pixels: &[u32; SPAN]) -> [u32; SPAN] {
        let mut out = [0; SPAN];
        for (run, light) in pixels
            .as_chunks::<8>()
            .0
            .iter()
            .zip(out.as_chunks_mut::<8>().0)
        {
            *light = if !differ(run, &[run[0]; 8]) {
                [self.one(run[0]); 8]
            } else {
                run.map(|p| self.one(p))
            };
        }
        out
    }

    fn one(&mut self, pixel: u32) -> u32 {
        let index = pixel >> 15 & 0x1c0 | pixel >> 10 & 0x38 | pixel >> 5 & 7;
        let entry = &mut self.entries[index as usize];
        if entry.0 != pixel {
            *entry = (pixel, emitted(pixel, self.gap));
        }
        entry.1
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
        filter.apply(frame, None, &mut [true; 4]);
        filter.output()[row * SPAN + 2]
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
        let mut previous: Option<Vec<u32>> = None;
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
            let mut changed = std::array::from_fn::<_, { SIZE.1 }, _>(|y| {
                let range = y * SIZE.0..(y + 1) * SIZE.0;
                previous
                    .as_ref()
                    .is_none_or(|old| old[range.clone()] != pixels[range])
            });
            filter.apply(&pixels, previous.as_deref(), &mut changed);
            previous = Some(pixels.clone());
            assert!(filter.output() == expected, "frame {frame} differs");
            for (y, expected) in expected.as_chunks::<{ SIZE.0 }>().0.iter().enumerate() {
                let before = &shown[y * SIZE.0..][..SIZE.0];
                assert_eq!(changed[y], before != expected, "frame {frame} row {y}");
            }
            shown = expected;
        }
    }

    #[test]
    fn large_repaints_and_unchanged_input_match_the_reference() {
        let (width, height) = (640, 64);
        let mut filter = CrtFilter::new(width, height);
        let mut glow = vec![[0; 3]; width * height];
        let mut previous: Option<Vec<u32>> = None;
        for brightness in [WHITE, GRAY, GRAY, 0, 0, 0] {
            let pixels: Vec<_> = (0..width * height)
                .map(|i| {
                    if i % 16 < 8 {
                        brightness
                    } else {
                        brightness ^ (i as u32 & 7)
                    }
                })
                .collect();
            let expected = reference(&mut glow, &pixels, width, height);
            let same = previous.as_ref() == Some(&pixels);
            filter.apply(&pixels, previous.as_deref(), &mut vec![!same; height]);
            assert!(filter.output() == expected);
            previous = Some(pixels);
        }
    }

    #[test]
    fn full_screen_transitions_keep_the_glow_and_dirty_rows() {
        let (width, height) = (640, 400);
        let mut filter = CrtFilter::new(width, height);
        filter.can_split = true;
        let mut glow = vec![[0; 3]; width * height];
        let mut previous: Option<Vec<u32>> = None;
        for color in [WHITE, GRAY, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0] {
            let mut pixels = vec![color; width * height];
            // A sprite straddles each band boundary during a full-screen fade.
            for y in [134, 268] {
                pixels[(y - 3) * width..(y + 3) * width].fill(0);
                pixels[y * width - 1..=y * width].fill(color);
            }
            let mut dirty = vec![previous.as_ref() != Some(&pixels); height];
            let old = glow.clone();
            let expected = reference(&mut glow, &pixels, width, height);
            filter.apply(&pixels, previous.as_deref(), &mut dirty);
            assert!(filter.output() == expected);
            for (y, (before, after)) in old.chunks(width).zip(glow.chunks(width)).enumerate() {
                assert_eq!(dirty[y], before != after, "row {y}");
            }
            previous = Some(pixels);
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
        let mut filter = CrtFilter::new(SPAN, 4);
        let frame = [GRAY; 4 * SPAN];
        filter.apply(&frame, None, &mut [true; 4]);
        let output = filter.output();
        assert!(output[SPAN + 1] & 0xff < output[1] & 0xff);
    }

    #[test]
    fn glow_brightens_and_warms_a_line() {
        let mut filter = CrtFilter::new(SPAN, 4);
        assert_eq!(center(&mut filter, &[GRAY; 4 * SPAN], 0), 0x008a_8a83);
    }

    #[test]
    fn afterglow_fades_red_slowest() {
        let mut filter = CrtFilter::new(SPAN, 4);
        filter.apply(&[GRAY; 4 * SPAN], None, &mut [true; 4]);
        assert_eq!(center(&mut filter, &[0; 4 * SPAN], 0), 0x004c_4527);
    }

    #[test]
    fn darken_rounds_every_glow_like_floating_point() {
        // The picture is symmetric, so one corner has every shade.
        let shades = (0..200).flat_map(|y| (0..320).map(move |x| vignette(x, y, 640, 400)));
        for shade in shades.filter(|&shade| shade != 1.0).chain([1.0]) {
            let factors = [darken_factor(shade); SPAN];
            for first in (0..=255).step_by(SPAN) {
                let glow = std::array::from_fn(|i| (first + i as u32) * 0x0001_0101);
                let mut output = [0; SPAN];
                darken(&mut output, &glow, &factors);
                let expected = glow.map(|glow| {
                    let level = (glow & 0xff) as f32 / 255.0 * shade * 255.0;
                    level.round() as u32 * 0x0001_0101
                });
                assert_eq!(output, expected, "shade {shade}");
            }
        }
    }

    #[test]
    fn vignette_darkens_only_the_corners() {
        assert!(vignette(0, 0, 640, 400) < 1.0 && vignette(320, 0, 640, 400) == 1.0);
    }
}
