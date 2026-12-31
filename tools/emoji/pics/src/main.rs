//! Packs emoji pictures as palette PNGs of the same size.
//! usage: pics IN_DIR OUT_DIR
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{env, error::Error, fs, path::Path, thread};

type Px = [f32; 4];
const CLEAR: Px = [0.0; 4];
const JOBS: usize = 6;
const COLOURS: usize = 128;
/// Pairs of people with two skin tones: there are hundreds of them.
const COLOURS_OF_PAIRS: usize = 64;
/// The part of the error that is passed on: enough against bands, too little for visible grain.
const DITHER: f32 = 0.25;

/// Premultiplied RGBA, 0..=255.
fn read(path: &Path) -> Result<(usize, Vec<Px>), Box<dyn Error>> {
    let mut decoder = png::Decoder::new(std::io::BufReader::new(fs::File::open(path)?));
    decoder.set_transformations(
        png::Transformations::normalize_to_color8() | png::Transformations::ALPHA,
    );
    let mut reader = decoder.read_info()?;
    let mut raw = vec![0; reader.output_buffer_size().ok_or("too big")?];
    let info = reader.next_frame(&mut raw)?;
    let n = info.color_type.samples();
    let pixels = raw[..info.buffer_size()].chunks_exact(n).map(|p| {
        // Almost clear and almost solid become exact: they pack better and nobody sees it.
        let a = match p[n - 1] {
            0..3 => 0.0,
            253.. => 255.0,
            a => f32::from(a),
        };
        let c = |i: usize| f32::from(p[if n == 2 { 0 } else { i }]) * a / 255.0;
        [c(0), c(1), c(2), a]
    });
    Ok((info.width as usize, pixels.collect()))
}

const W: [f32; 3] = [0.7, 1.0, 0.6];
/// Half of the length of `W`.
const ALPHA_WEIGHT: f32 = 0.68;

/// The square of a distance here is the sum of the squared weighted errors
/// over a black and over a white background, halved.
fn feature(p: Px) -> Px {
    let half = p[3] / 2.0;
    [
        W[0] * (p[0] - half),
        W[1] * (p[1] - half),
        W[2] * (p[2] - half),
        ALPHA_WEIGHT * p[3],
    ]
}

fn dist(a: &Px, b: &Px) -> f32 {
    (0..4).map(|i| (a[i] - b[i]) * (a[i] - b[i])).sum()
}

fn nearest(centres: &[Px], f: &Px) -> usize {
    let mut best = (0, f32::MAX);
    for (i, c) in centres.iter().enumerate() {
        let d = dist(c, f);
        if d < best.1 {
            best = (i, d);
        }
    }
    best.0
}

fn mean(points: &[Px]) -> Px {
    std::array::from_fn(|c| points.iter().map(|p| p[c]).sum::<f32>() / points.len() as f32)
}

/// Splits the box with the greatest error until there are `count`, then k-means.
fn palette(points: &mut [Px], count: usize) -> Vec<Px> {
    let measure = |b: &[Px]| {
        let m = mean(b);
        let var: Px = std::array::from_fn(|c| b.iter().map(|p| (p[c] - m[c]).powi(2)).sum());
        let axis = (0..4)
            .max_by(|&a, &b| var[a].total_cmp(&var[b]))
            .unwrap_or(0);
        (var.iter().sum::<f32>(), axis, m[axis])
    };
    let mut boxes = vec![(0, points.len(), measure(points))];
    while boxes.len() < count {
        let Some(i) = (0..boxes.len()).max_by(|&a, &b| boxes[a].2.0.total_cmp(&boxes[b].2.0))
        else {
            break;
        };
        let (from, till, (error, axis, cut)) = boxes[i];
        if error < 1.0 {
            break;
        }
        points[from..till].sort_unstable_by(|a, b| a[axis].total_cmp(&b[axis]));
        let mid = from
            + points[from..till]
                .partition_point(|p| p[axis] <= cut)
                .clamp(1, till - from - 1);
        boxes[i] = (from, mid, measure(&points[from..mid]));
        boxes.push((mid, till, measure(&points[mid..till])));
    }
    let mut centres: Vec<Px> = boxes.iter().map(|b| mean(&points[b.0..b.1])).collect();
    for _ in 0..12 {
        let mut sums = vec![(CLEAR, 0.0); centres.len()];
        for p in points.iter() {
            let s = &mut sums[nearest(&centres, p)];
            (0..4).for_each(|c| s.0[c] += p[c]);
            s.1 += 1.0;
        }
        for (centre, (sum, n)) in centres.iter_mut().zip(sums).filter(|(_, s)| s.1 > 0.0) {
            *centre = sum.map(|v| v / n);
        }
    }
    centres
}

fn pack(px: &[Px], width: usize, colours: usize) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut points: Vec<Px> = px
        .iter()
        .filter(|p| p[3] > 0.0)
        .map(|&p| feature(p))
        .collect();
    // Index 0 is the clear one. The other colours are rounded first, so that dithering knows the real error.
    let mut table = vec![[0u8; 4]];
    for f in palette(&mut points, colours - 1) {
        let a = f[3] / ALPHA_WEIGHT;
        let c = |i: usize| (f[i] / W[i] + a / 2.0) * 255.0 / a.max(1.0);
        table.push([c(0), c(1), c(2), a].map(|v| v.round().clamp(0.0, 255.0) as u8));
    }
    table[1..].sort_unstable();
    table.dedup();
    let real: Vec<Px> = table
        .iter()
        .map(|t| {
            let a = f32::from(t[3]);
            let c = |i: usize| f32::from(t[i]) * a / 255.0;
            [c(0), c(1), c(2), a]
        })
        .collect();
    let centres: Vec<Px> = real.iter().map(|&p| feature(p)).collect();
    // Floyd-Steinberg, only a part of the error, never into clear pixels.
    let mut error = vec![CLEAR; px.len() + width + 1];
    let mut data = Vec::with_capacity(px.len());
    for (i, p) in px.iter().enumerate() {
        if p[3] == 0.0 {
            data.push(0);
            continue;
        }
        let want: Px = std::array::from_fn(|c| (p[c] + error[i][c]).clamp(0.0, 255.0));
        let k = nearest(&centres, &feature(want));
        data.push(k as u8);
        let x = i % width;
        for (to, part, ok) in [
            (i + 1, 7.0, x + 1 < width),
            (i + width - 1, 3.0, x > 0),
            (i + width, 5.0, true),
            (i + width + 1, 1.0, x + 1 < width),
        ] {
            if ok {
                (0..4).for_each(|c| error[to][c] += (want[c] - real[k][c]) * part / 16.0 * DITHER);
            }
        }
    }
    let table = table
        .into_iter()
        .map(|t| oxipng::RGBA8::new(t[0], t[1], t[2], t[3]))
        .collect();
    let (w, h) = (width as u32, (px.len() / width) as u32);
    let raw = oxipng::RawImage::new(
        w,
        h,
        oxipng::ColorType::Indexed { palette: table },
        oxipng::BitDepth::Eight,
        data,
    )?;
    Ok(raw.create_optimized_png(&oxipng::Options::max_compression())?)
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = env::args().collect();
    let [_, from, to] = args.as_slice() else {
        return Err("usage: pics IN_DIR OUT_DIR".into());
    };
    let mut names: Vec<String> = fs::read_dir(from)?
        .map(|e| Ok(e?.file_name().to_string_lossy().into_owned()))
        .collect::<Result<_, std::io::Error>>()?;
    names.retain(|n| n.ends_with(".png"));
    names.sort();
    fs::create_dir_all(to)?;
    let next = AtomicUsize::new(0);
    thread::scope(|s| {
        let workers: Vec<_> = (0..JOBS)
            .map(|_| {
                s.spawn(|| -> Result<(), String> {
                    while let Some(name) = names.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let tones = name
                            .split(['_', '.'])
                            .filter(|p| ("1f3fb"..="1f3ff").contains(p))
                            .count();
                        let colours = if tones > 1 { COLOURS_OF_PAIRS } else { COLOURS };
                        read(&Path::new(from).join(name))
                            .and_then(|(width, px)| pack(&px, width, colours))
                            .and_then(|png| Ok(fs::write(Path::new(to).join(name), png)?))
                            .map_err(|e| format!("{name}: {e}"))?;
                    }
                    Ok(())
                })
            })
            .collect();
        workers
            .into_iter()
            .try_for_each(|w| w.join().unwrap_or(Err("a worker panicked".into())))
    })?;
    Ok(())
}
