//! Showing option values: `:set opt?` and `:set all`. Split from `set_cmd.rs` (#1388).

use super::{OptDef, OptVal};

/// How `:set opt?` shows a value: `  name=value` for a number or string, `  name` / `noname` for a
/// boolean (nvim's `showoneopt`).
#[must_use]
pub fn show_one(def: &OptDef, val: OptVal) -> String {
    match val {
        OptVal::Bool(true) => format!("  {}", def.name),
        OptVal::Bool(false) => format!("no{}", def.name),
        // `'wildchar'` / `'wildcharm'` show their key (`wildchar=<Tab>`), as nvim's `wc_use_keyname`.
        OptVal::Num(n) if matches!(def.opt, super::Opt::WildChar | super::Opt::WildCharM) => {
            format!("  {}={}", def.name, crate::input::options::key::show_key(n))
        }
        OptVal::Num(n) => format!("  {}={n}", def.name),
        OptVal::Str(s) => format!("  {}={s}", def.name),
        OptVal::Text(s) => format!("  {}={s}", def.name),
    }
}

/// The rows of an option listing (`:set`, `:set all`) on a `cols`-wide screen, the way nvim's
/// `showoptions` lays them out: a title row, then the short entries in columns 20 cells apart, filled
/// column by column, then every entry too long for a column on a row of its own. An entry is measured and
/// padded in screen cells ([`ruse_core::chars::cells::str_cells`], INV-WIDTH), as nvim's `vim_strsize` and
/// `msg_advance` count them: `showbreak=↪↪↪` takes 13 cells and fits a column (#2503).
#[must_use]
pub fn listing(title: &str, items: &[(&OptDef, OptVal)], cols: usize) -> Vec<String> {
    const INC: usize = 20;
    const GAP: usize = 3;
    let mut rows = vec![title.to_string()];
    let fits = |d: &OptDef, v: &OptVal| match v {
        OptVal::Bool(_) => true,
        _ => ruse_core::chars::cells::str_cells(&show_one(d, v.clone()), false) - 2 <= INC - GAP,
    };
    let short: Vec<String> = items
        .iter()
        .filter(|(d, v)| fits(d, v))
        .map(|(d, v)| show_one(d, v.clone()))
        .collect();
    if !short.is_empty() {
        let ncols = ((cols + GAP).saturating_sub(3) / INC).max(1);
        let nrows = short.len().div_ceil(ncols);
        for r in 0..nrows {
            let mut line = String::new();
            let mut width = 0;
            for (k, item) in short.iter().enumerate().skip(r).step_by(nrows) {
                let col = (k / nrows) * INC;
                while width < col {
                    line.push(' ');
                    width += 1;
                }
                line.push_str(item);
                width += ruse_core::chars::cells::str_cells(item, false);
            }
            rows.push(line);
        }
    }
    rows.extend(
        items
            .iter()
            .filter(|(d, v)| !fits(d, v))
            .map(|(d, v)| show_one(d, v.clone())),
    );
    rows
}
