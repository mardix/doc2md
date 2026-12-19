//! Site template for crawls (`main_content`): Markdown blocks that repeat across a site's pages
//! (menus, footers, banners the page markup did not label) are learned as pages are converted
//! and removed before enrichment, so the LLM sees only each page's own content.

use crate::markdown::Segment;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

/// A block is part of the site's template once it has been seen on at least this many pages
/// and on at least half of the pages converted so far.
const MIN_PAGES: u32 = 3;
/// Shorter blocks are never removed: short lines ("Example:", "Yes") repeat as real content.
const MIN_BLOCK_CHARS: usize = 20;
/// Never leave a page with less text than this; keep it whole instead.
const MIN_KEPT_CHARS: usize = 100;
/// Distinct blocks remembered per crawl.
const MAX_BLOCKS: usize = 200_000;

#[derive(Debug, Default)]
pub struct SiteTemplate {
    inner: Mutex<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    pages: u32,
    counts: HashMap<[u8; 16], u32>,
}

/// Blank-line separated blocks: `(start, end_of_block_and_trailing_blank_lines, candidate)`.
/// Headings and anything inside a code fence are never candidates.
fn blocks(content: &str) -> Vec<(usize, usize, bool)> {
    let mut out: Vec<(usize, usize, bool)> = Vec::new();
    let (mut in_fence, mut cur): (bool, Option<(usize, bool)>) = (false, None);
    let mut pos = 0;
    for line in content.split_inclusive('\n') {
        let t = line.trim();
        let fence = t.starts_with("```") || t.starts_with("~~~");
        if t.is_empty() && !in_fence {
            if let Some((s, c)) = cur.take() {
                out.push((s, pos, c));
            }
        } else {
            let (_, c) = cur.get_or_insert((pos, true));
            if in_fence || fence || t.starts_with('#') {
                *c = false;
            }
        }
        if fence {
            in_fence = !in_fence;
        }
        pos += line.len();
    }
    if let Some((s, c)) = cur {
        out.push((s, pos, c));
    }
    // Each block runs up to the next one, so its blank lines go with it.
    for i in 0..out.len() {
        out[i].1 = out.get(i + 1).map_or(content.len(), |n| n.0);
    }
    out
}

fn key(block: &str) -> Option<[u8; 16]> {
    let norm = block.split_whitespace().collect::<Vec<_>>().join(" ");
    (norm.chars().count() >= MIN_BLOCK_CHARS).then(|| blake3::hash(norm.as_bytes()).as_bytes()[..16].try_into().unwrap())
}

impl SiteTemplate {
    /// Record this page's blocks, then remove the ones repeated across the site. Segment
    /// offsets follow. Returns how many blocks were removed.
    pub fn apply(&self, content: &mut String, segments: &mut [Segment]) -> usize {
        let blocks = blocks(content);
        let keys: Vec<Option<[u8; 16]>> = blocks.iter().map(|&(s, e, c)| if c { key(&content[s..e]) } else { None }).collect();
        let distinct: HashSet<[u8; 16]> = keys.iter().flatten().copied().collect();
        let repeated: HashSet<[u8; 16]> = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.pages += 1;
            for k in &distinct {
                if let Some(n) = g.counts.get_mut(k) {
                    *n += 1;
                } else if g.counts.len() < MAX_BLOCKS {
                    g.counts.insert(*k, 1);
                }
            }
            let pages = g.pages;
            distinct.into_iter().filter(|k| g.counts.get(k).is_some_and(|&n| n >= MIN_PAGES && n * 2 >= pages)).collect()
        };
        if repeated.is_empty() {
            return 0;
        }
        let drop: Vec<(usize, usize)> =
            blocks.iter().zip(&keys).filter(|(_, k)| k.is_some_and(|k| repeated.contains(&k))).map(|(&(s, e, _), _)| (s, e)).collect();
        let mut out = String::with_capacity(content.len());
        let mut last = 0;
        for &(s, e) in &drop {
            out.push_str(&content[last..s]);
            last = e;
        }
        out.push_str(&content[last..]);
        if out.chars().filter(|c| !c.is_whitespace()).count() < MIN_KEPT_CHARS {
            return 0;
        }
        for seg in segments.iter_mut() {
            // The part of each removed block that lies before the segment's start.
            let removed: usize = drop.iter().map(|&(s, e)| e.min(seg.start).saturating_sub(s)).sum();
            seg.start -= removed;
        }
        *content = out;
        drop.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MENU: &str = "- [Home](/) - [Products](/p) - [Pricing](/pricing) - [Contact](/contact)";
    const FOOTER: &str = "© 2026 Example Inc. All rights reserved. [Privacy](/privacy) · [Terms](/terms)";

    fn page(i: usize) -> String {
        format!(
            "{MENU}\n\n# Page {i}\n\nThis is the unique body text of page number {i}, long enough to be kept on its own merits.\n\n## Overview\n\n```\npip install example\n```\n\n{FOOTER}\n"
        )
    }

    #[test]
    fn learns_and_removes_repeated_blocks() {
        let t = SiteTemplate::default();
        let mut removed = Vec::new();
        let mut last = String::new();
        for i in 0..5 {
            let mut c = page(i);
            removed.push(t.apply(&mut c, &mut []));
            last = c;
        }
        assert_eq!(removed, [0, 0, 2, 2, 2], "learned once seen on 3 pages");
        assert!(!last.contains("Products") && !last.contains("All rights reserved"), "{last}");
        assert!(last.contains("# Page 4") && last.contains("unique body text of page number 4"), "{last}");
        assert!(last.contains("## Overview") && last.contains("pip install example"), "headings and code are never removed: {last}");
    }

    #[test]
    fn never_empties_a_page_and_shifts_segments() {
        let t = SiteTemplate::default();
        for _ in 0..3 {
            let mut c = format!("{MENU}\n\n{FOOTER}\n");
            assert_eq!(t.apply(&mut c, &mut []), 0, "a page that would be left empty is kept whole");
        }
        let mut c = format!(
            "{MENU}\n\nBody text that belongs to this page only and is long enough to be kept around here, well past the minimum length that a page must keep after cleaning.\n\n{FOOTER}\n"
        );
        let mut segs = [Segment { start: c.find("Body").unwrap(), kind: crate::markdown::SpanKind::Page, from: 1, to: 1 }];
        assert_eq!(t.apply(&mut c, &mut segs), 2);
        assert_eq!(segs[0].start, 0);
        assert!(c.starts_with("Body text"));
    }
}
