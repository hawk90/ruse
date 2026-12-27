//! The line test of `:filter` (#609).

use ruse_core::Workspace;

/// A line test: whether a print command shows a line.
pub(crate) type LineTest = Box<dyn Fn(&str) -> bool>;

/// The line test a `:filter` asks for (`:help :filter`): the lines that match `pat` (`!`: that do not),
/// compiled with the focused view's search case. No filter keeps every line.
///
/// # Errors
/// The pattern's error when it does not compile.
pub(crate) fn filter_keep(
    ws: &Workspace,
    filter: Option<&(String, bool)>,
) -> Result<LineTest, ruse_core::RegexError> {
    let Some((pat, bang)) = filter else {
        return Ok(Box::new(|_| true));
    };
    if pat.is_empty() {
        return Ok(Box::new(|_| true));
    }
    let re = ruse_core::pattern::Regex::compile(pat, ws.focused().view.search_options())?;
    let bang = *bang;
    Ok(Box::new(move |line: &str| {
        re.find_at(line, ruse_core::BytePos(0)).is_some() != bang
    }))
}
