use std::fmt::Write as _;

use crate::names::normalize_name;

pub type Pt = (f32, f32);

pub struct Tile {
    pub points: Vec<Pt>,
    pub label_at: Pt,
}

pub fn gem_layout(n: usize, w: f32, h: f32, gap: f32) -> Vec<Tile> {
    if !(1..=10).contains(&n) || !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return Vec::new();
    }

    let outer = [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)];
    let center = (w / 2.0, h / 2.0);
    let gap = gap.max(0.0) / 2.0;
    let center_tile = |rectangle: [Pt; 4]| Tile {
        points: inset(rectangle.into(), center, gap),
        label_at: center,
    };
    if n == 1 {
        return vec![center_tile(outer)];
    }
    if n == 2 {
        return vec![
            wedge(outer[..3].to_vec(), center, gap),
            wedge(vec![outer[0], outer[2], outer[3]], center, gap),
        ];
    }

    // A similar inner rectangle leaves the same fraction of each wedge in the ring.
    // Give the facet one tile's share of the area so the ring and facet tiles match.
    let inner = (n >= 7).then(|| {
        let scale = 1.0 / (n as f32).sqrt();
        outer.map(|(x, y)| {
            (
                center.0 + (x - center.0) * scale,
                center.1 + (y - center.1) * scale,
            )
        })
    });
    let count = n - usize::from(inner.is_some());
    let mut tiles = Vec::with_capacity(n);
    for i in 0..count {
        // Each of the four edges sweeps a quarter of the rectangle's area.
        let start = 4.0 * i as f32 / count as f32;
        let end = 4.0 * (i + 1) as f32 / count as f32;
        let mut points = edge_span(&outer, start, end);
        if let Some(inner) = &inner {
            points.extend(edge_span(inner, start, end).into_iter().rev());
        } else {
            points.push(center);
        }
        tiles.push(wedge(points, center, gap));
    }
    if let Some(inner) = inner {
        tiles.push(center_tile(inner));
    }
    tiles
}

fn edge_span(rect: &[Pt; 4], start: f32, end: f32) -> Vec<Pt> {
    let along_edge = |pos: f32| {
        let edge = pos as usize % 4;
        let (x0, y0) = rect[edge];
        let (x1, y1) = rect[(edge + 1) % 4];
        let t = pos.fract();
        (x0 + (x1 - x0) * t, y0 + (y1 - y0) * t)
    };
    let corners = (start as usize + 1..end.ceil() as usize).map(|i| rect[i]);
    std::iter::once(along_edge(start))
        .chain(corners)
        .chain(std::iter::once(along_edge(end)))
        .collect()
}

fn edges(points: &[Pt]) -> impl Iterator<Item = (Pt, Pt)> + '_ {
    points
        .iter()
        .copied()
        .zip(points.iter().copied().cycle().skip(1))
}

fn centroid(points: &[Pt]) -> Option<Pt> {
    let (mut x, mut y, mut area) = (0.0, 0.0, 0.0);
    for ((x0, y0), (x1, y1)) in edges(points) {
        let cross = x0 * y1 - x1 * y0;
        area += cross;
        x += (x0 + x1) * cross;
        y += (y0 + y1) * cross;
    }
    (area != 0.0).then(|| (x / (3.0 * area), y / (3.0 * area)))
}

fn inset(mut points: Vec<Pt>, (cx, cy): Pt, gap: f32) -> Vec<Pt> {
    for (x, y) in &mut points {
        let (dx, dy) = (cx - *x, cy - *y);
        let distance = dx.hypot(dy);
        if distance > 0.0 {
            let step = gap.min(distance) / distance;
            *x += dx * step;
            *y += dy * step;
        }
    }
    points
}

fn wedge(points: Vec<Pt>, center: Pt, gap: f32) -> Tile {
    let before = centroid(&points).unwrap_or(center);
    let points = inset(points, before, gap);
    let (cx, cy) = centroid(&points).unwrap_or(before);
    Tile {
        points,
        label_at: (cx + (cx - center.0) * 0.25, cy + (cy - center.1) * 0.25),
    }
}

pub fn hit_test(tiles: &[Tile], x: f32, y: f32) -> Option<usize> {
    tiles.iter().position(|tile| {
        if tile.points.len() < 3 {
            return false;
        }
        let mut inside = false;
        for ((x0, y0), (x1, y1)) in edges(&tile.points) {
            if (x - x0) * (y1 - y0) == (y - y0) * (x1 - x0)
                && (x0.min(x1)..=x0.max(x1)).contains(&x)
                && (y0.min(y1)..=y0.max(y1)).contains(&y)
            {
                return true;
            }
            if (y0 > y) != (y1 > y) && x < x0 + (y - y0) * (x1 - x0) / (y1 - y0) {
                inside = !inside;
            }
        }
        inside
    })
}

pub fn svg_path(points: &[Pt]) -> String {
    let Some((&(x, y), rest)) = points.split_first() else {
        return String::new();
    };
    let mut path = format!("M {x} {y}");
    for &(x, y) in rest {
        write!(path, " L {x} {y}").expect("writing to a string cannot fail");
    }
    path.push_str(" Z");
    path
}

/// Pick the higher WCAG contrast against an sRGB `#rrggbb` background.
pub fn text_on(bg_hex: &str) -> &'static str {
    let Some(rgb) = bg_hex
        .strip_prefix('#')
        .filter(|hex| hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        .and_then(|hex| u32::from_str_radix(hex, 16).ok())
    else {
        return "#ffffff";
    };
    let linear_channel = |shift: u32| {
        let value = ((rgb >> shift) & 255) as f64 / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    let luminance =
        0.2126 * linear_channel(16) + 0.7152 * linear_channel(8) + 0.0722 * linear_channel(0);
    if (luminance + 0.05) / 0.05 >= 1.05 / (luminance + 0.05) {
        "#000000"
    } else {
        "#ffffff"
    }
}

pub fn initials(name: &str) -> String {
    let name = normalize_name(name);
    let mut version_words = name.split(|c: char| !c.is_alphanumeric() && c != '.');
    if let Some(version) = version_words.find(|word| {
        word.contains('.')
            && word
                .split('.')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    }) {
        let mut initials: String = version.chars().take(3).collect();
        if let Some(letter) =
            version_words.find_map(|suffix| suffix.chars().find(|c| c.is_alphabetic()))
        {
            initials.push(' ');
            initials.extend(letter.to_uppercase());
        }
        return initials;
    }
    // Skip short project tags so related avatars get distinct initials.
    let words: Vec<&str> = name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let mut rest = words.as_slice();
    if let Some((tag, tail)) = rest.split_first() {
        let project = tag.len() == 2 && tag.bytes().all(|b| b.is_ascii_uppercase());
        if project {
            rest = tail;
        }
    }
    if rest
        .first()
        .is_some_and(|tag| tag.eq_ignore_ascii_case("OC"))
    {
        rest = &rest[1..];
    }
    if rest.len() < words.len() {
        if let Some(first) = rest.first() {
            return if first.chars().count() <= 3 {
                first.to_uppercase()
            } else {
                first.chars().take(3).collect()
            };
        }
    }
    words
        .iter()
        .filter_map(|word| word.chars().next())
        .flat_map(char::to_uppercase)
        .take(3)
        .collect()
}

pub fn page_sizes(total: usize, per_page: usize) -> Vec<usize> {
    if total == 0 || per_page == 0 {
        return Vec::new();
    }
    let pages = total.div_ceil(per_page);
    let size = total / pages;
    let extra = total % pages;
    (0..pages).map(|i| size + usize::from(i < extra)).collect()
}
