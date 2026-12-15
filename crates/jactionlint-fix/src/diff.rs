//! The unified diff of `--diff` and `jactionlint update --diff` (fix_diff.go).

/// `unifiedDiff`: the changes from `old` to `new` as a unified diff with three lines of context, or an empty string
/// when they are the same. The names are the paths in the headers of the diff.
pub fn unified_diff(old_name: &str, new_name: &str, old_src: &[u8], new_src: &[u8]) -> String {
    if old_src == new_src {
        return String::new();
    }
    let a = split_diff_lines(old_src);
    let b = split_diff_lines(new_src);

    let mut ops: Vec<DiffOp> = Vec::new();
    let mut pre = 0;
    while pre < a.len() && pre < b.len() && a[pre] == b[pre] {
        pre += 1;
    }
    let mut suf = 0;
    while suf < a.len() - pre && suf < b.len() - pre && a[a.len() - 1 - suf] == b[b.len() - 1 - suf] {
        suf += 1;
    }
    for l in &a[..pre] {
        ops.push(DiffOp { kind: b' ', text: l });
    }
    ops.extend(myers_diff(&a[pre..a.len() - suf], &b[pre..b.len() - suf]));
    for l in &a[a.len() - suf..] {
        ops.push(DiffOp { kind: b' ', text: l });
    }

    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(
        format!("--- {}\n+++ {}\n", diff_header_name(old_name), diff_header_name(new_name)).as_bytes(),
    );
    const CONTEXT: usize = 3;
    let mut i = 0;
    while i < ops.len() {
        if ops[i].kind == b' ' {
            i += 1;
            continue;
        }
        // A hunk starts `CONTEXT` lines before the first change and goes on while the changes are closer than
        // 2*CONTEXT lines to each other
        let start = i.saturating_sub(CONTEXT);
        let mut end = i;
        while end < ops.len() {
            if ops[end].kind != b' ' {
                end += 1;
                continue;
            }
            let mut j = end;
            while j < ops.len() && ops[j].kind == b' ' {
                j += 1;
            }
            if j == ops.len() || j - end > 2 * CONTEXT {
                end = (end + CONTEXT).min(ops.len());
                break;
            }
            end = j;
        }
        let (mut old_start, mut new_start) = (1, 1);
        for o in &ops[..start] {
            if o.kind != b'+' {
                old_start += 1;
            }
            if o.kind != b'-' {
                new_start += 1;
            }
        }
        let (mut old_count, mut new_count) = (0, 0);
        for o in &ops[start..end] {
            if o.kind != b'+' {
                old_count += 1;
            }
            if o.kind != b'-' {
                new_count += 1;
            }
        }
        out.extend_from_slice(
            format!("@@ -{} +{} @@\n", diff_range(old_start, old_count), diff_range(new_start, new_count)).as_bytes(),
        );
        for o in &ops[start..end] {
            out.push(o.kind);
            let (text, no_eol) = match o.text.strip_suffix(NO_EOL_MARK) {
                Some(t) => (t, true),
                None => (o.text, false),
            };
            out.extend_from_slice(text);
            out.push(b'\n');
            if no_eol {
                out.extend_from_slice(b"\\ No newline at end of file\n");
            }
        }
        i = end;
    }
    // The texts are bytes: a file which is not UTF-8 has its bytes in the diff, as in v2
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// `diffHeaderName`: the name for the `---` and `+++` lines. patch(1) reads the name up to the first white space
/// unless a tab ends it, so a name with a space gets the tab that git writes after it too.
fn diff_header_name(name: &str) -> String {
    if name.contains(' ') { format!("{name}\t") } else { name.to_string() }
}

fn diff_range(start: usize, count: usize) -> String {
    match count {
        0 => format!("{},0", start - 1),
        1 => format!("{start}"),
        _ => format!("{start},{count}"),
    }
}

/// `noEOLMark` is put after the last line of a text which has no line break, so that the line differs from the same
/// line with a line break.
const NO_EOL_MARK: &[u8] = b"\x00";

/// `splitDiffLines`: the lines of the text without their "\n". A "\r" before the "\n" stays in the line so that the
/// diff shows it. The last line without a line break ends with [`NO_EOL_MARK`].
fn split_diff_lines(s: &[u8]) -> Vec<Vec<u8>> {
    if s.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<Vec<u8>> = s.split(|&c| c == b'\n').map(<[u8]>::to_vec).collect();
    if lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
        return lines;
    }
    if let Some(l) = lines.last_mut() {
        l.extend_from_slice(NO_EOL_MARK);
    }
    lines
}

#[derive(Clone, Copy)]
struct DiffOp<'a> {
    /// b' ', b'-' or b'+'
    kind: u8,
    text: &'a [u8],
}

/// `maxDiffEdits`: the number of changed lines after which [`myers_diff`] gives up on finding the shortest edit
/// script and returns every line of a as removed and every line of b as added.
const MAX_DIFF_EDITS: usize = 3000;

/// `myersDiff`: the shortest edit script from a to b (Myers, "An O(ND) Difference Algorithm and Its Variations"),
/// which is what diff -u shows.
fn myers_diff<'a>(a: &'a [Vec<u8>], b: &'a [Vec<u8>]) -> Vec<DiffOp<'a>> {
    let (n, m) = (a.len(), b.len());
    if n == 0 || m == 0 {
        return replace_all_ops(a, b);
    }
    let max_d = (n + m).min(MAX_DIFF_EDITS) as isize;
    let offset = max_d + 1;
    let mut v = vec![0isize; (2 * max_d + 3) as usize];
    let mut trace: Vec<Vec<isize>> = Vec::new();
    let mut found: isize = -1;
    'search: for d in 0..=max_d {
        // Only the diagonals -d..d are used in this round, so only they are saved
        let mut k = -d;
        while k <= d {
            let mut x = if k == -d || (k != d && v[(offset + k - 1) as usize] < v[(offset + k + 1) as usize]) {
                v[(offset + k + 1) as usize]
            } else {
                v[(offset + k - 1) as usize] + 1
            };
            let mut y = x - k;
            while (x as usize) < n && y >= 0 && (y as usize) < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[(offset + k) as usize] = x;
            if x as usize >= n && y >= 0 && y as usize >= m {
                found = d;
                trace.push(v[(offset - d) as usize..=(offset + d) as usize].to_vec());
                break 'search;
            }
            k += 2;
        }
        trace.push(v[(offset - d) as usize..=(offset + d) as usize].to_vec());
    }
    if found < 0 {
        return replace_all_ops(a, b);
    }
    // Walk back from the end to the start
    let mut rev: Vec<DiffOp<'a>> = Vec::new();
    let (mut x, mut y) = (n as isize, m as isize);
    let mut d = found;
    while d > 0 {
        let prev = &trace[(d - 1) as usize]; // the diagonals -(d-1)..(d-1)
        let at = |k: isize| prev[(k + (d - 1)) as usize];
        let k = x - y;
        let pk = if k == -d || (k != d && at(k - 1) < at(k + 1)) { k + 1 } else { k - 1 };
        let px = at(pk);
        let py = px - pk;
        // where the snake of this round starts, after the removal of a line, or after the addition of one
        let (sx, sy) = if pk == k + 1 { (px, py + 1) } else { (px + 1, py) };
        while x > sx && y > sy {
            x -= 1;
            y -= 1;
            rev.push(DiffOp { kind: b' ', text: &a[x as usize] });
        }
        if pk == k + 1 {
            y -= 1;
            rev.push(DiffOp { kind: b'+', text: &b[y as usize] });
        } else {
            x -= 1;
            rev.push(DiffOp { kind: b'-', text: &a[x as usize] });
        }
        d -= 1;
    }
    while x > 0 && y > 0 {
        x -= 1;
        y -= 1;
        rev.push(DiffOp { kind: b' ', text: &a[x as usize] });
    }
    rev.reverse();
    rev
}

fn replace_all_ops<'a>(a: &'a [Vec<u8>], b: &'a [Vec<u8>]) -> Vec<DiffOp<'a>> {
    let mut ops = Vec::with_capacity(a.len() + b.len());
    ops.extend(a.iter().map(|l| DiffOp { kind: b'-', text: l }));
    ops.extend(b.iter().map(|l| DiffOp { kind: b'+', text: l }));
    ops
}

#[cfg(test)]
mod tests;
