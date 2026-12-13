//! 原生回放导出。锁内仅复制图所需的作者、收件人及时间，不复制正文和附件。

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};

use base64::Engine;
use moc_protocol::methods::SwarmReplay;

use super::invalid;
use super::journal::Tx;
use crate::CoreError;

pub(super) struct Frames {
    names: Vec<String>,
    groups: Vec<String>,
    events: Vec<(u64, usize, Vec<usize>)>,
}

pub(super) fn frames(tx: &Tx, options: &SwarmReplay) -> Frames {
    let mut members: Vec<_> = tx
        .state
        .view
        .members
        .iter()
        .filter(|m| {
            !m.kind.is_some_and(|k| k.auxiliary())
                && (!options.hide_idle || m.posts > 0 || m.kind.is_none())
        })
        .collect();
    if options.hive {
        members.sort_by_key(|m| &m.group);
    }
    let index: HashMap<_, _> = members
        .iter()
        .enumerate()
        .map(|(i, m)| (&m.name, i))
        .collect();
    let events = tx
        .store
        .posts
        .iter()
        .filter_map(|post| {
            let m = &post.message;
            if m.control {
                return None;
            }
            let from = *index.get(&m.author)?;
            let recipients = if m.broadcast && !options.broadcast {
                Vec::new()
            } else {
                m.recipients
                    .iter()
                    .filter_map(|name| index.get(name).copied())
                    .collect()
            };
            Some((m.at_ms, from, recipients))
        })
        .collect();
    Frames {
        names: members.iter().map(|m| m.name.clone()).collect(),
        groups: members.iter().map(|m| m.group.clone()).collect(),
        events,
    }
}

const WIDTH: usize = 600;
const HEIGHT: usize = 420;
const COLORS: &[u8] = &[
    247, 248, 250, 203, 210, 224, 100, 119, 154, 42, 70, 118, 31, 109, 238, 39, 150, 119, 255, 255,
    255,
];
type Point = (i32, i32);

fn layout(f: &Frames, hive: bool) -> Vec<Point> {
    let mut groups = BTreeMap::new();
    if hive {
        for g in &f.groups {
            *groups.entry(g).or_insert(0usize) += 1;
        }
    }
    let mut prev = None;
    let mut row = 0;
    let mut col = 0;
    f.groups
        .iter()
        .enumerate()
        .map(|(i, g)| {
            if !hive {
                let angle = i as f32 * std::f32::consts::TAU / f.names.len() as f32;
                return (
                    300 + (236.0 * angle.sin()) as i32,
                    201 - (158.0 * angle.cos()) as i32,
                );
            }
            if prev != Some(g) {
                row += 1;
                col = 0;
                prev = Some(g);
            }
            col += 1;
            (
                (WIDTH * col / (groups[g] + 1)) as i32,
                (HEIGHT * row / (groups.len() + 1)) as i32,
            )
        })
        .collect()
}

fn dot(buf: &mut [u8], (x, y): Point, radius: i32, color: u8) {
    for dy in -radius..=radius {
        for dx in -radius..=radius {
            if dx * dx + dy * dy <= radius * radius
                && ((x + dx) as usize) < WIDTH
                && ((y + dy) as usize) < HEIGHT
            {
                buf[(y + dy) as usize * WIDTH + (x + dx) as usize] = color;
            }
        }
    }
}

fn line(buf: &mut [u8], a: Point, b: Point, weight: u32, current: bool) {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let length = dx.abs().max(dy.abs()).max(1);
    for i in 0..=length {
        let p = (a.0 + dx * i / length, a.1 + dy * i / length);
        dot(
            buf,
            p,
            weight.ilog2().min(3) as i32,
            if current { 4 } else { 1 },
        );
    }
}

/// 数字与短名使用 5×7 点阵，避免导出时依赖系统字体。无对应字形的名字保留名册编号。
fn label(buf: &mut [u8], p: Point, text: &str, ink: u8) {
    const GLYPHS: [[u8; 5]; 37] = [
        [62, 81, 73, 69, 62],
        [0, 66, 127, 64, 0],
        [66, 97, 81, 73, 70],
        [33, 65, 69, 75, 49],
        [24, 20, 18, 127, 16],
        [39, 69, 69, 69, 57],
        [60, 74, 73, 73, 48],
        [1, 113, 9, 5, 3],
        [54, 73, 73, 73, 54],
        [6, 73, 73, 41, 30],
        [126, 17, 17, 17, 126],
        [127, 73, 73, 73, 54],
        [62, 65, 65, 65, 34],
        [127, 65, 65, 34, 28],
        [127, 73, 73, 73, 65],
        [127, 9, 9, 9, 1],
        [62, 65, 73, 73, 122],
        [127, 8, 8, 8, 127],
        [0, 65, 127, 65, 0],
        [32, 64, 65, 63, 1],
        [127, 8, 20, 34, 65],
        [127, 64, 64, 64, 64],
        [127, 2, 12, 2, 127],
        [127, 4, 8, 16, 127],
        [62, 65, 65, 65, 62],
        [127, 9, 9, 9, 6],
        [62, 65, 81, 33, 94],
        [127, 9, 25, 41, 70],
        [70, 73, 73, 73, 49],
        [1, 1, 127, 1, 1],
        [63, 64, 64, 64, 63],
        [31, 32, 64, 32, 31],
        [63, 64, 56, 64, 63],
        [99, 20, 8, 20, 99],
        [3, 4, 120, 4, 3],
        [97, 81, 73, 69, 67],
        [8, 8, 8, 8, 8],
    ];
    let x = p.0 - 3 * text.len() as i32;
    for (i, c) in text.bytes().enumerate() {
        let idx = (c as char).to_digit(36).unwrap_or(36) as usize;
        for (col, bits) in GLYPHS[idx].iter().enumerate() {
            for row in 0..7 {
                if bits & (1 << row) != 0 {
                    dot(buf, (x + (i * 6 + col) as i32, p.1 + row), 0, ink);
                }
            }
        }
    }
}

pub(super) fn encode(f: Frames, options: &SwarmReplay) -> Result<String, CoreError> {
    let points = layout(&f, options.hive);
    let mut out = Vec::new();
    if f.events.is_empty() {
        return Err(invalid("No messages to replay."));
    }
    let speed = u64::from(options.speed.clamp(1, 8));
    {
        let mut enc = gif::Encoder::new(&mut out, WIDTH as u16, HEIGHT as u16, COLORS)
            .map_err(|e| invalid(e.to_string()))?;
        enc.set_repeat(gif::Repeat::Infinite)
            .map_err(|e| invalid(e.to_string()))?;
        let mut weights = BTreeMap::new();
        let mut buf = vec![0; WIDTH * HEIGHT];
        // 上限约束单次导出的帧数；采样之间的所有事件仍累计入边权。
        let stride = f.events.len().div_ceil(400);
        for (i, (time, from, to)) in f.events.iter().enumerate() {
            for &dest in to {
                *weights.entry((*from, dest)).or_insert(0u32) += 1;
            }
            if (i + 1) % stride != 0 && i + 1 < f.events.len() {
                continue;
            }
            buf.fill(0);
            for (&(a, b), &n) in &weights {
                line(
                    &mut buf,
                    points[a],
                    points[b],
                    n,
                    a == *from && to.contains(&b),
                );
            }
            for (idx, &p) in points.iter().enumerate() {
                dot(
                    &mut buf,
                    p,
                    13,
                    if *from == idx {
                        4
                    } else if to.contains(&idx) {
                        5
                    } else {
                        3
                    },
                );
                label(&mut buf, (p.0, p.1 - 3), &(idx + 1).to_string(), 6);
                let name = &f.names[idx];
                if name.is_ascii() {
                    label(&mut buf, (p.0, p.1 + 18), &name[..name.len().min(16)], 3);
                }
            }
            for x in 0..WIDTH * (i + 1) / f.events.len() {
                dot(&mut buf, (x as i32, HEIGHT as i32 - 3), 1, 4);
            }
            let ticks = if options.realtime {
                f.events
                    .get(i + stride)
                    .map_or(100, |e| (e.0.saturating_sub(*time) / 10).clamp(10, 500))
            } else {
                70
            };
            enc.write_frame(&gif::Frame {
                width: WIDTH as u16,
                height: HEIGHT as u16,
                delay: (ticks / speed).max(2) as u16,
                buffer: Cow::Borrowed(&buf),
                ..Default::default()
            })
            .map_err(|e| invalid(e.to_string()))?;
        }
    }
    Ok(base64::engine::general_purpose::STANDARD.encode(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gif_contains_each_replay_step() {
        let frames = Frames {
            names: vec!["author".into(), "review".into()],
            groups: vec!["a".into(), "b".into()],
            events: vec![(0, 0, vec![1]), (500, 1, vec![0])],
        };
        let encoded = encode(
            frames,
            &SwarmReplay {
                speed: 2,
                realtime: true,
                broadcast: true,
                hide_idle: false,
                hive: false,
            },
        )
        .unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap();
        let mut gif = gif::DecodeOptions::new()
            .read_info(bytes.as_slice())
            .unwrap();
        assert_eq!(gif.read_next_frame().unwrap().unwrap().delay, 25);
        assert!(gif.read_next_frame().unwrap().is_some());
        assert!(gif.read_next_frame().unwrap().is_none());
    }
}
