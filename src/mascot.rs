//! Puffkip, the compact half-block pufferfish mascot.
//!
//! Each mood is drawn on a 16 x 12 pixel canvas and folded into 16 columns by
//! 6 terminal rows using half blocks. Colour mode uses the turquoise, cream
//! and coral palette; `NO_COLOR` mode keeps the silhouettes and facial details
//! readable with block density alone.

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

const COLUMNS: usize = 16;
const LINES: usize = 6;
const PIXEL_ROWS: usize = LINES * 2;
const FRAMES: usize = 2;

const BODY: Color = Color::Rgb(82, 238, 212);
const FIN: Color = Color::Rgb(22, 158, 172);
const BELLY: Color = Color::Rgb(255, 247, 218);
const CORAL: Color = Color::Rgb(255, 129, 105);
const INK: Color = Color::Rgb(16, 32, 56);
const LIGHT: Color = Color::Rgb(141, 230, 255);

#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub enum Mood {
    Idle,
    Swimming,
    Puffy,
    Alert,
    Recovering,
    Drain,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Pixel {
    Empty,
    Body,
    Fin,
    Belly,
    Coral,
    Ink,
    Light,
}

type Art = [[&'static str; PIXEL_ROWS]; FRAMES];
type Grid = [[Pixel; COLUMNS]; PIXEL_ROWS];

// Tucked tail, closed eyes and a lazy rising bubble.
static IDLE: Art = [
    [
        "................",
        "..............L.",
        "........S.......",
        "......BBBBB.....",
        "..TT.BBBBBBB....",
        ".TTTBKKBBBKKB...",
        "TTTTBRBBKKBRB...",
        ".TTTBBWWWWWBB...",
        "..TT.BWWWWWB....",
        "......BWWWB.....",
        "................",
        "................",
    ],
    [
        "...............L",
        "................",
        "........S.......",
        "......BBBBB.....",
        "..TT.BBBBBBB....",
        "..TTBKKBBBKKB...",
        ".TTTBRBBKKBRB...",
        "TTTTBBWWWWWBB...",
        ".TTT.BWWWWWB....",
        "......BWWWB.....",
        "................",
        "................",
    ],
];

// Bright eyes, a swept dorsal fin and a wagging tail leaving bubbles behind.
static SWIMMING: Art = [
    [
        "................",
        ".....SS.........",
        "......SBBBB....L",
        ".....BLLBBBB....",
        ".TT.BLKBBBKLB.L.",
        "TTTBBKKBBBKKBB..",
        "TTTBRBBBKKBBRB..",
        "TTTBBBWWWWWBBB..",
        ".TT.BWWWWWWWB...",
        ".....BWWWWWB....",
        "......BWWWB.....",
        "................",
    ],
    [
        "................",
        ".....SS........L",
        "......SBBBB.....",
        ".....BLLBBBB..L.",
        "....BLKBBBKLB...",
        ".TTBBKKBBBKKBB..",
        "TTTBRBBBKKBBRB..",
        "TTTBBBWWWWWBBB..",
        "TTT.BWWWWWWWB...",
        ".TT..BWWWWWB....",
        "......BWWWB.....",
        "................",
    ],
];

// Fully inflated with a surrounding crown of spines and a small pout.
static PUFFY: Art = [
    [
        ".....S..S..S....",
        "......BBBBB.....",
        "...SBBBBBBBBBS..",
        "...BLKBBBBBKLB..",
        "..BBKKBBBBBKKBB.",
        ".SBBBBBBRRBBBBBS",
        "..BRRBBBKKBBRRB.",
        "T.BBBBWWWWWBBBBS",
        "TTBBBWWWWWWWBBB.",
        "TTTBBWWWWWWWBB..",
        "....BBWWWWWBB...",
        "......BWWWB.....",
    ],
    [
        "....S..S..S..S..",
        ".....BBBBBBB....",
        "..S.BBBBBBBBB.S.",
        "...BLKBBBBBKLB..",
        "..BBKKBBBBBKKBB.",
        ".SBBBBBBRRBBBBBS",
        "..BRRBBBKKBBRRB.",
        "..BBBBWWWWWBBBB.",
        "TTBBBWWWWWWWBBB.",
        "TTTBBWWWWWWWBB..",
        "....BBWWWWWBB...",
        ".....BBWWWBB....",
    ],
];

// Upright, wide-eyed, one fin raised and a coral exclamation mark.
static ALERT: Art = [
    [
        "...............R",
        "............TT.R",
        "......BBBBBTT...",
        ".....BLLBBBBT...",
        "....BLKBBBKLB..R",
        "....BKKBBBKKB...",
        "....RBBBKKBBR...",
        "..TTBBWWWWWBB...",
        ".TT..BWWWWWB....",
        "TT....BWWWB.....",
        "TT.....SWS......",
        "................",
    ],
    [
        "...............R",
        "...........TT..R",
        "......BBBBBTTT..",
        ".....BLLBBBBT...",
        "....BLKBBBKLB..R",
        "....BKKBBBKKB...",
        "....RBBBKKBBR...",
        "..TTBBWWWWWBB...",
        ".TT..BWWWWWB....",
        "TT....BWWWB.....",
        "TTT....SWS......",
        "................",
    ],
];

// Small curled puff resting with happy closed eyes and a floating coral heart.
static RECOVERING: Art = [
    [
        "................",
        "............R.R.",
        "..........L.RRR.",
        ".............R..",
        ".......BBBB.....",
        "......BKBBKB....",
        ".....BKBBBBKB...",
        ".....BRBKKBRB...",
        "..TTTBBWWWWBB...",
        "TTT...BWWWWB....",
        "TT.....BWWB.....",
        "................",
    ],
    [
        "............R.R.",
        "..........L.RRR.",
        ".............R..",
        "................",
        ".......BBBB.....",
        "......BKBBKB....",
        ".....BKBBBBKB...",
        ".....BRBKKBRB...",
        "..TTTBBWWWWBB...",
        "TTTT..BWWWWB....",
        "TTT....BWWB.....",
        "................",
    ],
];

// Deflated and sagging low, tired closed eyes, escaping bubbles and a coral puff.
static DRAIN: Art = [
    [
        "................",
        "................",
        "...............L",
        "................",
        "..............L.",
        ".............L..",
        "......BBBBB..R..",
        "....BKKBBBKKB...",
        ".TTBRBBBBBBBRB..",
        "TTBBBBBBKKBBBBB.",
        "TTTBBWWWWWWWBB..",
        "TT...SWWWWWS....",
    ],
    [
        "................",
        "...............L",
        "................",
        "..............L.",
        ".............L..",
        "................",
        "......BBBBB..R..",
        "....BKKBBBKKB...",
        ".TTBRBBBBBBBRB..",
        "TTBBBBBBKKBBBBB.",
        "TTTBBWWWWWWWBB..",
        "TTT..SWWWWWS....",
    ],
];

impl Pixel {
    const fn color(self) -> Option<Color> {
        match self {
            Self::Empty => None,
            Self::Body => Some(BODY),
            Self::Fin => Some(FIN),
            Self::Belly => Some(BELLY),
            Self::Coral => Some(CORAL),
            Self::Ink => Some(INK),
            Self::Light => Some(LIGHT),
        }
    }
}

fn frames(mood: Mood) -> &'static Art {
    match mood {
        Mood::Idle => &IDLE,
        Mood::Swimming => &SWIMMING,
        Mood::Puffy => &PUFFY,
        Mood::Alert => &ALERT,
        Mood::Recovering => &RECOVERING,
        Mood::Drain => &DRAIN,
    }
}

fn parse(art: &[&str; PIXEL_ROWS]) -> Grid {
    let mut grid = [[Pixel::Empty; COLUMNS]; PIXEL_ROWS];
    for (row, text) in art.iter().enumerate() {
        debug_assert_eq!(text.len(), COLUMNS);
        for (column, byte) in text.bytes().enumerate() {
            grid[row][column] = match byte {
                b'.' => Pixel::Empty,
                b'B' => Pixel::Body,
                b'T' | b'S' => Pixel::Fin,
                b'W' => Pixel::Belly,
                b'R' => Pixel::Coral,
                b'K' => Pixel::Ink,
                b'L' => Pixel::Light,
                _ => {
                    debug_assert!(false, "unknown Puffkip pixel byte");
                    Pixel::Empty
                }
            };
        }
    }
    grid
}

fn half_block(top: Pixel, bottom: Pixel) -> (&'static str, Style) {
    match (top.color(), bottom.color()) {
        (None, None) => (" ", Style::default()),
        (Some(fg), None) => ("▀", Style::default().fg(fg)),
        (None, Some(bg)) => ("▄", Style::default().fg(bg)),
        (Some(fg), Some(bg)) if fg == bg => ("█", Style::default().fg(fg)),
        (Some(fg), Some(bg)) => ("▀", Style::default().fg(fg).bg(bg)),
    }
}

fn monochrome(top: Pixel, bottom: Pixel) -> char {
    if top == Pixel::Empty && bottom == Pixel::Empty {
        return ' ';
    }
    if top == Pixel::Ink || bottom == Pixel::Ink {
        return '█';
    }
    if top == Pixel::Coral || bottom == Pixel::Coral {
        return '▓';
    }
    if matches!(top, Pixel::Empty | Pixel::Light)
        && matches!(bottom, Pixel::Empty | Pixel::Light)
        && (top == Pixel::Light || bottom == Pixel::Light)
    {
        return '░';
    }
    if top == Pixel::Empty {
        return '▄';
    }
    if bottom == Pixel::Empty {
        return '▀';
    }
    if matches!(top, Pixel::Fin) || matches!(bottom, Pixel::Fin) {
        '▓'
    } else if top == Pixel::Body || bottom == Pixel::Body {
        '▒'
    } else {
        '░'
    }
}

/// Render Puffkip for `mood` at animation `tick`.
///
/// Returns six lines, each exactly sixteen columns wide. With `color == false`
/// the mascot uses only unstyled block glyphs so `NO_COLOR` output stays intact.
pub fn sprite(mood: Mood, tick: u64, color: bool) -> Vec<Line<'static>> {
    let art = &frames(mood)[(tick % FRAMES as u64) as usize];
    let grid = parse(art);
    let mut lines = Vec::with_capacity(LINES);
    for line in 0..LINES {
        let top = &grid[line * 2];
        let bottom = &grid[line * 2 + 1];
        if color {
            let spans: Vec<Span<'static>> = top
                .iter()
                .zip(bottom)
                .map(|(&upper, &lower)| {
                    let (glyph, style) = half_block(upper, lower);
                    Span::styled(glyph, style)
                })
                .collect();
            lines.push(Line::from(spans));
        } else {
            let text: String = top
                .iter()
                .zip(bottom)
                .map(|(&upper, &lower)| monochrome(upper, lower))
                .collect();
            lines.push(Line::from(Span::raw(text)));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOODS: [Mood; 6] = [
        Mood::Idle,
        Mood::Swimming,
        Mood::Puffy,
        Mood::Alert,
        Mood::Recovering,
        Mood::Drain,
    ];

    fn text(lines: &[Line<'static>]) -> Vec<String> {
        lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .flat_map(|span| span.content.chars())
                    .collect()
            })
            .collect()
    }

    fn fingerprint(lines: &[Line<'static>]) -> String {
        lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| format!("{:?}/{:?}:{}", span.style.fg, span.style.bg, span.content))
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn opaque(mood: Mood, frame: usize) -> usize {
        parse(&frames(mood)[frame])
            .iter()
            .flatten()
            .filter(|&&pixel| pixel != Pixel::Empty)
            .count()
    }

    #[test]
    fn mood_is_a_copyable_value() {
        fn clone_it<T: Clone>(value: &T) -> T {
            value.clone()
        }

        let moods = MOODS;
        let copied = moods[0];
        let cloned = clone_it(&moods[3]);
        assert_eq!(copied, Mood::Idle);
        assert_eq!(cloned, Mood::Alert);
        assert_eq!(moods[2], Mood::Puffy);
        assert_ne!(Mood::Alert, Mood::Drain);
        assert_eq!(format!("{:?}", Mood::Recovering), "Recovering");
    }

    #[test]
    fn sprite_stays_compact_in_every_mood_and_mode() {
        for mood in MOODS {
            for color in [true, false] {
                for tick in [0, 1, 2, 3, 17, u64::MAX] {
                    let lines = sprite(mood, tick, color);
                    assert_eq!(lines.len(), LINES, "{mood:?} tick {tick} color {color}");
                    for line in &lines {
                        let columns: usize = line
                            .spans
                            .iter()
                            .map(|span| span.content.chars().count())
                            .sum();
                        assert_eq!(columns, COLUMNS, "{mood:?} tick {tick} color {color}");
                        assert_eq!(line.width(), COLUMNS, "{mood:?} tick {tick} color {color}");
                    }
                }
            }
        }
    }

    #[test]
    fn color_mode_uses_half_blocks_and_palette_only() {
        let palette = [BODY, FIN, BELLY, CORAL, INK, LIGHT];
        for mood in MOODS {
            let lines = sprite(mood, 0, true);
            let mut used = Vec::new();
            for line in &lines {
                for span in &line.spans {
                    assert!(
                        span.content
                            .chars()
                            .all(|c| matches!(c, ' ' | '▀' | '▄' | '█'))
                    );
                    for color in [span.style.fg, span.style.bg].into_iter().flatten() {
                        assert!(palette.contains(&color), "{mood:?} used {color:?}");
                        used.push(color);
                    }
                }
            }
            assert!(used.contains(&BODY), "{mood:?} lost turquoise");
            assert!(used.contains(&BELLY), "{mood:?} lost cream");
            assert!(used.contains(&CORAL), "{mood:?} lost coral");
        }
    }

    #[test]
    fn monochrome_keeps_density_art_without_styles() {
        let allowed = [' ', '▀', '▄', '█', '░', '▒', '▓'];
        for mood in MOODS {
            for tick in [0, 1] {
                let lines = sprite(mood, tick, false);
                let art = text(&lines);
                assert!(
                    art.iter()
                        .flat_map(|line| line.chars())
                        .any(|c| "█▓▒░".contains(c)),
                    "{mood:?} has no shaded detail"
                );
                for line in &lines {
                    for span in &line.spans {
                        assert!(span.style.fg.is_none(), "{mood:?} tinted monochrome text");
                        assert!(
                            span.style.bg.is_none(),
                            "{mood:?} tinted monochrome background"
                        );
                        assert!(
                            span.content.chars().all(|c| allowed.contains(&c)),
                            "{mood:?} emitted an unexpected glyph"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn every_mood_has_a_distinct_silhouette() {
        let rendered: Vec<(Mood, Vec<String>)> = MOODS
            .iter()
            .map(|&mood| (mood, text(&sprite(mood, 0, false))))
            .collect();
        for (index, (mood, art)) in rendered.iter().enumerate() {
            for (other_mood, other_art) in &rendered[index + 1..] {
                assert_ne!(art, other_art, "{mood:?} and {other_mood:?} look identical");
                let mask = |rows: &[String]| -> Vec<bool> {
                    rows.iter()
                        .flat_map(|line| line.chars())
                        .map(|c| c != ' ')
                        .collect()
                };
                assert_ne!(
                    mask(art),
                    mask(other_art),
                    "{mood:?} and {other_mood:?} share a silhouette"
                );
            }
        }
    }

    #[test]
    fn puffy_is_the_most_inflated_and_has_spines() {
        let puffy = opaque(Mood::Puffy, 0);
        for mood in MOODS {
            if mood != Mood::Puffy {
                assert!(puffy > opaque(mood, 0), "Puffy must out-inflate {mood:?}");
            }
        }
        let grid = parse(&frames(Mood::Puffy)[0]);
        assert_eq!(grid[0][5], Pixel::Fin);
        assert_eq!(grid[0][8], Pixel::Fin);
        assert_eq!(grid[0][11], Pixel::Fin);

        let alert = parse(&frames(Mood::Alert)[0]);
        assert_eq!(alert[0][15], Pixel::Coral);
        assert_eq!(alert[1][15], Pixel::Coral);
        assert_eq!(alert[4][15], Pixel::Coral);
    }

    #[test]
    fn tick_animates_subtly_and_repeats() {
        for mood in MOODS {
            for color in [true, false] {
                let frame_zero = fingerprint(&sprite(mood, 0, color));
                let frame_one = fingerprint(&sprite(mood, 1, color));
                assert_ne!(frame_zero, frame_one, "{mood:?} color {color} is static");
                assert_eq!(
                    frame_zero,
                    fingerprint(&sprite(mood, 2, color)),
                    "{mood:?} color {color} does not loop"
                );
                assert_eq!(
                    frame_one,
                    fingerprint(&sprite(mood, 9, color)),
                    "{mood:?} color {color} drifts at odd ticks"
                );
            }
            let first = text(&sprite(mood, 0, false));
            let second = text(&sprite(mood, 1, false));
            let changed: usize = first
                .iter()
                .zip(&second)
                .flat_map(|(a, b)| a.chars().zip(b.chars()))
                .filter(|(a, b)| a != b)
                .count();
            assert!(
                (1..24).contains(&changed),
                "{mood:?} changed {changed} cells; expected a subtle animation"
            );
        }
    }
}
