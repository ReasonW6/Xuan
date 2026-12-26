//! Recognizes tables in what was copied, and draws them: from spreadsheets, web pages, documents
//! and Markdown.

use super::app::App;
use super::canvas::{Canvas, Rect, Style, rect};
use super::look::{find_terms, is_code};
use super::theme::Theme;

/// Cells do not merge more than this, whatever a page says, and there are no more columns.
const MOST_SPAN: usize = 1000;
/// What would have more cells than this, with those that are empty, is shown as a text.
const MOST_CELLS: usize = 100_000;
/// Rows are only as high as their text needs in tables with up to so many cells. Measuring takes
/// too long for others, in which every cell shows one line.
const FEW_CELLS: usize = 240;
/// Lines of a cell in such a table at most.
const MOST_LINES: u32 = 8;
/// Longer lines than this are not needed to find out how wide a column is.
const LONG_CELL: usize = 60;

/// How a table is drawn.
struct Measures {
    style: Style,
    head: Style,
    /// Space above and below the text of a cell, and beside it.
    above: f32,
    beside: f32,
    /// Width of columns at least, and at most if there is not enough space.
    narrow: f32,
    wide: f32,
}

const PAGE: Measures = Measures {
    style: Style::Label,
    head: Style::LabelMedium,
    above: 6.0,
    beside: 10.0,
    narrow: 36.0,
    wide: 190.0,
};
const LIST: Measures = Measures {
    style: Style::Caption,
    head: Style::Caption,
    above: 4.0,
    beside: 9.0,
    narrow: 30.0,
    wide: 130.0,
};
/// Height of a row in the list.
pub const LIST_ROW: f32 = 24.0;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cell {
    pub text: String,
    pub is_bold: bool,
    /// How many columns and rows it covers.
    pub span: (usize, usize),
}

impl Cell {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_bold: false,
            span: (1, 1),
        }
    }

    fn is_number(&self) -> bool {
        let text = self.text.trim();
        let digits = text.trim_start_matches(['-', '+', '−', '(', '¥', '￥', '$', '€', '£']);
        let digits = digits.trim_end_matches(['%', ')', '‰']);
        digits.starts_with(|first: char| first.is_ascii_digit())
            && digits
                .chars()
                .all(|digit| digit.is_ascii_digit() || matches!(digit, ',' | '.' | ' '))
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Table {
    /// Every row has as many cells as there are columns. Those that another one covers are `None`.
    rows: Vec<Vec<Option<Cell>>>,
    /// The first row names the columns.
    has_head: bool,
    /// Columns that only have numbers below their names. These stand at the right.
    numbers: Vec<bool>,
}

impl Table {
    /// A table made of tabs or in Markdown, and nothing else. `goes_on` tells that the last row may
    /// be cut off. Spreadsheets and pages also provide formatting (`is_rich`), so what they copy may
    /// have rows of different lengths.
    pub fn from_text(text: &str, goes_on: bool, is_rich: bool) -> Option<Self> {
        if text.contains('\t') {
            Self::from_tabs(text, goes_on, is_rich)
        } else if text.contains('|') {
            Self::from_markdown(text, goes_on)
        } else {
            None
        }
    }

    fn from_tabs(text: &str, goes_on: bool, is_rich: bool) -> Option<Self> {
        let mut rows = split_tabs(text.trim_end_matches(['\r', '\n']), goes_on);
        let columns = rows.iter().map(Vec::len).max()?;
        // A single line with one tab may just as well be a sentence.
        if columns < 2 || (rows.len() < 2 && (!is_rich || columns < 3)) {
            return None;
        }
        // Documents have tabs behind the numbers of a list.
        let is_marker = |row: &Vec<String>| {
            let marker = row[0].trim();
            marker.chars().count() <= 5
                && (marker.ends_with(['.', ')', '、', '）'])
                    || matches!(
                        marker,
                        "•" | "·" | "-" | "*" | "o" | "§" | "\u{f0b7}" | "\u{f0a7}"
                    ))
        };
        let mut with_tabs = rows.iter().filter(|row| row.len() > 1);
        if columns == 2 && with_tabs.all(is_marker) {
            return None;
        }
        // And in front of a paragraph.
        let has_text = |column: &usize| {
            let mut cells = rows.iter().filter_map(|row| row.get(*column));
            cells.any(|cell| !cell.trim().is_empty())
        };
        if (0..columns).filter(has_text).count() < 2 {
            return None;
        }
        // Entries begin with their first word, so empty cells before it are missing. A row without
        // any tab is a title rather than that.
        let first = &mut rows[0];
        if (2..columns).contains(&first.len()) && is_rich {
            let missing = columns - first.len();
            first.splice(0..0, vec![String::new(); missing]);
        }
        let count = rows.len();
        let is_full = |(index, row): (usize, &Vec<String>)| {
            row.len() == columns || (goes_on && index + 1 == count)
        };
        let full = rows.iter().enumerate().filter(|row| is_full(*row)).count();
        // Merged cells make rows shorter. With two columns these would look like paragraphs.
        let is_table = if is_rich && columns > 2 {
            full * 2 > count
        } else {
            full == count
        };
        if !is_table || count * columns > MOST_CELLS {
            return None;
        }
        let rows = rows.into_iter().map(|row| {
            let mut cells: Vec<_> = row.into_iter().map(|text| Some(Cell::new(text))).collect();
            cells.resize_with(columns, || Some(Cell::new("")));
            cells
        });
        Some(Self::new(rows.collect(), None))
    }

    fn from_markdown(text: &str, goes_on: bool) -> Option<Self> {
        let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
        let head = split_pipes(lines.next()?);
        let is_rule = |cell: &String| {
            let inner = cell.trim_start_matches(':').trim_end_matches(':');
            !inner.is_empty() && inner.bytes().all(|byte| byte == b'-')
        };
        let rule = split_pipes(lines.next()?);
        if head.len() < 2 || rule.len() != head.len() || !rule.iter().all(is_rule) {
            return None;
        }
        let columns = head.len();
        let mut rows = vec![head];
        let mut lines = lines.peekable();
        while let Some(line) = lines.next() {
            let is_cut_off = goes_on && lines.peek().is_none();
            if !line.contains('|') && !is_cut_off {
                return None;
            }
            rows.push(split_pipes(line));
        }
        if rows.len() * columns > MOST_CELLS {
            return None;
        }
        let rows = rows.into_iter().map(|row| {
            let mut cells: Vec<_> = row.iter().map(|text| Some(plain_cell(text))).collect();
            cells.resize_with(columns, || Some(Cell::new("")));
            cells
        });
        Some(Self::new(rows.collect(), Some(true)))
    }

    /// Puts cells into columns in the way of HTML. `heads` tells whether the first row was made of
    /// headings, if that is known.
    pub fn from_cells(cells: Vec<Vec<Cell>>, has_head: bool) -> Option<Self> {
        let count = cells.len();
        // Each cell with the column it begins in.
        let mut placed: Vec<Vec<(usize, Cell)>> = Vec::with_capacity(count);
        // For each column, up to which row it is covered from above.
        let mut covered: Vec<usize> = Vec::new();
        // For each column, whether a cell begins there, and whether there is text in one of them.
        let mut begins: Vec<Option<bool>> = Vec::new();
        for (index, row) in cells.into_iter().enumerate() {
            let mut at = 0;
            let mut cells = Vec::with_capacity(row.len());
            for mut cell in row {
                while covered.get(at).is_some_and(|end| *end > index) {
                    at += 1;
                }
                if at >= MOST_SPAN {
                    break;
                }
                // Below the last row is nothing to cover.
                let (columns, below) = cell.span;
                cell.span = (
                    columns.clamp(1, MOST_SPAN - at),
                    below.clamp(1, MOST_SPAN).min(count - index),
                );
                let end = at + cell.span.0;
                if cell.span.1 > 1 {
                    covered.resize(covered.len().max(end), 0);
                    covered[at..end].fill(index + cell.span.1);
                }
                begins.resize(begins.len().max(end), None);
                begins[at] = Some(begins[at] == Some(true) || !cell.text.trim().is_empty());
                cells.push((at, cell));
                at = end;
            }
            placed.push(cells);
        }
        // Pages place pictures and lines of text with tables too.
        if begins
            .iter()
            .filter(|begins| **begins == Some(true))
            .count()
            < 2
        {
            return None;
        }
        // Pages have cells that say to cover more columns than there are, and rows that are hidden or
        // covered completely. How many are there before each one?
        let before = |begins: &mut dyn Iterator<Item = bool>| {
            let mut before = vec![0];
            before.extend(begins.scan(0, |count, begins| {
                *count += usize::from(begins);
                Some(*count)
            }));
            before
        };
        let left = before(&mut begins.iter().map(Option::is_some));
        let above = before(&mut placed.iter().map(|cells| !cells.is_empty()));
        let (count, columns) = (above[count], left[begins.len()]);
        if count * columns > MOST_CELLS {
            return None;
        }
        let mut rows = vec![vec![Some(Cell::new("")); columns]; count];
        for (index, cells) in placed.into_iter().enumerate() {
            for (at, mut cell) in cells {
                let (start, end) = (left[at], left[at + cell.span.0]);
                let (first, last) = (above[index], above[index + cell.span.1]);
                cell.span = (end - start, last - first);
                for row in &mut rows[first..last] {
                    row[start..end].fill(None);
                }
                rows[first][start] = Some(cell);
            }
        }
        Some(Self::new(rows, has_head.then_some(true)))
    }

    fn new(rows: Vec<Vec<Option<Cell>>>, has_head: Option<bool>) -> Self {
        let columns = rows.first().map_or(0, Vec::len);
        // The names of the columns are in the first row, or in the second one below a title.
        let has_text = |cell: &&Cell| !cell.text.trim().is_empty();
        let is_title = |row: &Vec<_>| row.iter().flatten().filter(has_text).count() == 1;
        let names = 1 + usize::from(rows.first().is_some_and(is_title));
        let numbers: Vec<bool> = (0..columns)
            .map(|column| {
                let below = rows.iter().skip(names);
                let below = below.filter_map(|row| row[column].as_ref());
                let mut below = below.filter(|cell| !cell.text.trim().is_empty()).peekable();
                below.peek().is_some() && below.all(Cell::is_number)
            })
            .collect();
        // Without a hint, words above numbers are the names of these.
        let is_head = || {
            let mut first = rows[0].iter().zip(&numbers);
            let is_name = |cell: &Option<Cell>| {
                let cell = cell.as_ref();
                cell.is_some_and(|cell| !cell.text.trim().is_empty() && !cell.is_number())
            };
            let all_bold = |row: &Vec<Option<Cell>>| row.iter().flatten().all(|cell| cell.is_bold);
            (numbers.contains(&true) && first.all(|(cell, _)| is_name(cell)))
                || (rows.len() > 1 && all_bold(&rows[0]) && !all_bold(&rows[1]))
        };
        let has_head = has_head.unwrap_or_else(is_head);
        Self {
            rows,
            has_head,
            numbers,
        }
    }

    /// How many rows and columns there are.
    pub fn size(&self) -> (usize, usize) {
        (self.rows.len(), self.numbers.len())
    }

    fn style(&self, measures: &Measures, row: usize, cell: &Cell) -> Style {
        if cell.is_bold || (row == 0 && self.has_head) {
            measures.head
        } else {
            measures.style
        }
    }

    /// Widths of the columns for a table that has this `space`. It is filled, but some tables need
    /// more. Only the first `count` rows are looked at.
    fn widths(
        &self,
        canvas: &mut Canvas,
        measures: &Measures,
        space: f32,
        count: usize,
    ) -> Vec<f32> {
        // Measuring takes much longer than counting, so only the longest ones are measured.
        let guess = |cell: &Cell| {
            let lines = cell.text.lines().map(|line| {
                let letters = line.chars().take(LONG_CELL);
                letters
                    .map(|letter| if letter.is_ascii() { 5 } else { 9 })
                    .sum::<u32>()
            });
            lines.max().unwrap_or(0)
        };
        let columns = self.numbers.len();
        let mut widths = vec![0f32; columns];
        for (column, width) in widths.iter_mut().enumerate() {
            let cells = self.rows.iter().take(count).enumerate();
            let cells = cells.filter_map(|(row, cells)| Some((row, cells[column].as_ref()?)));
            // What covers several columns fits into them somehow.
            let mut cells: Vec<_> = cells
                .filter(|(_, cell)| cell.span.0 == 1 && !cell.text.is_empty())
                .map(|(row, cell)| (guess(cell), row, cell))
                .collect();
            cells.sort_by_key(|(length, row, _)| (std::cmp::Reverse(*length), *row));
            for (_, row, cell) in cells.into_iter().take(3) {
                let style = self.style(measures, row, cell);
                for line in cell.text.lines().take(MOST_LINES as usize) {
                    let line: String = line.chars().take(LONG_CELL).collect();
                    *width = width.max(canvas.layout(&line, style, 5000.0, 1).width);
                }
            }
            *width = (width.ceil() + 1.0 + 2.0 * measures.beside).max(measures.narrow);
        }
        fit(&mut widths, space, measures.wide);
        widths
    }
}

/// Makes wide columns narrower as far as that is necessary and possible, or all of them wider.
fn fit(widths: &mut [f32], space: f32, wide: f32) {
    let sum = |widths: &[f32]| widths.iter().sum::<f32>();
    let whole = sum(widths);
    if whole <= space {
        // The space goes to those that need the most.
        for width in widths {
            *width *= space / whole;
        }
        return;
    }
    let least: f32 = widths.iter().map(|width| width.min(wide)).sum();
    if least >= space {
        for width in widths {
            *width = width.min(wide);
        }
        return;
    }
    // Between the two, all of the wide ones end at the same width.
    let (mut low, mut high) = (wide, space);
    for _ in 0..24 {
        let middle = (low + high) / 2.0;
        let needed: f32 = widths.iter().map(|width| width.min(middle)).sum();
        if needed > space {
            high = middle
        } else {
            low = middle
        }
    }
    for width in widths {
        *width = width.min(low);
    }
}

/// Rows of cells between tabs. Spreadsheets put cells with several lines in quotes.
fn split_tabs(text: &str, goes_on: bool) -> Vec<Vec<String>> {
    let (mut rows, mut row) = (Vec::new(), Vec::new());
    let mut rest = text;
    loop {
        let quoted = rest.strip_prefix('"');
        let quoted = quoted.and_then(|text| unquote(text, goes_on));
        let (cell, behind) = quoted.unwrap_or_else(|| {
            let (cell, behind) = rest.split_at(rest.find(['\t', '\n']).unwrap_or(rest.len()));
            (cell.trim_end_matches('\r').to_owned(), behind)
        });
        row.push(cell);
        let ends = !behind.starts_with('\t');
        if ends {
            rows.push(std::mem::take(&mut row));
        }
        let behind = behind.strip_prefix('\r').unwrap_or(behind);
        match behind.strip_prefix(['\t', '\n']) {
            Some(behind) => rest = behind,
            None => return rows,
        }
    }
}

/// What is in quotes, of which the first one is gone already, and what is behind them. That can only
/// be the end of the cell, or of the text if that `goes_on`.
fn unquote(text: &str, goes_on: bool) -> Option<(String, &str)> {
    let mut cell = String::new();
    let mut rest = text;
    loop {
        let Some((part, behind)) = rest.split_once('"') else {
            // With more cells behind it, the quote is only a letter.
            let is_cut_off = goes_on && !text.contains('\t');
            return is_cut_off.then(|| ((cell + rest).replace('\r', ""), ""));
        };
        cell.push_str(part);
        if let Some(behind) = behind.strip_prefix('"') {
            cell.push('"');
            rest = behind;
        } else if behind.is_empty() || behind.starts_with(['\t', '\n', '\r']) {
            return Some((cell.replace('\r', ""), behind));
        } else {
            return None;
        }
    }
}

/// The cells of a line of Markdown.
fn split_pipes(line: &str) -> Vec<String> {
    let line = line.trim();
    let line = line.strip_prefix('|').unwrap_or(line);
    let mut cells = vec![String::new()];
    let mut letters = line.chars().peekable();
    while let Some(letter) = letters.next() {
        match letter {
            '\\' if letters.peek() == Some(&'|') => {
                letters.next();
                cells.last_mut().unwrap_or(&mut String::new()).push('|');
            }
            '|' => cells.push(String::new()),
            letter => cells.last_mut().unwrap_or(&mut String::new()).push(letter),
        }
    }
    if cells.len() > 1 && cells.last().is_some_and(|cell| cell.trim().is_empty()) {
        cells.pop();
    }
    cells.iter().map(|cell| cell.trim().to_owned()).collect()
}

/// A cell of Markdown without the signs for emphasis and code.
fn plain_cell(text: &str) -> Cell {
    let bold = text
        .strip_prefix("**")
        .and_then(|text| text.strip_suffix("**"));
    let is_bold = bold.is_some_and(|text| !text.contains("**"));
    let text = text.replace("**", "").replace('`', "");
    let text = ["<br>", "<br/>", "<br />"]
        .iter()
        .fold(text, |text, line| text.replace(line, "\n"));
    Cell {
        is_bold,
        ..Cell::new(text)
    }
}

/// What a text entry shows of a table, if it is one. Code is no table, even if it has tabs.
pub fn of_text(text: &str, goes_on: bool, is_rich: bool) -> Option<Table> {
    let table = Table::from_text(text, goes_on, is_rich)?;
    (!is_code(text)).then_some(table)
}

/// A table on the page of the preview, laid out for a width.
pub struct Grid {
    table: Table,
    space: f32,
    widths: Vec<f32>,
    /// Where the rows begin, and where the last one ends.
    tops: Vec<f32>,
}

impl Grid {
    pub fn new(table: Table) -> Self {
        Self {
            table,
            space: 0.0,
            widths: Vec::new(),
            tops: Vec::new(),
        }
    }

    pub fn table(&self) -> &Table {
        &self.table
    }

    /// Lays the table out and returns its size.
    pub fn arrange(&mut self, canvas: &mut Canvas, space: f32) -> (f32, f32) {
        if self.space != space {
            self.space = space;
            let count = self.table.rows.len();
            self.widths = self.table.widths(canvas, &PAGE, space, count);
            self.tops = self.measure(canvas);
        }
        let height = self.tops.last().copied().unwrap_or(0.0);
        (self.widths.iter().sum(), height)
    }

    fn measure(&self, canvas: &mut Canvas) -> Vec<f32> {
        let line = PAGE.style.line_height() + 2.0 * PAGE.above;
        let (rows, columns) = self.table.size();
        let mut tops = vec![0.0; rows + 1];
        for (row, cells) in self.table.rows.iter().enumerate() {
            let mut height = line;
            if rows * columns <= FEW_CELLS {
                for (column, cell) in cells.iter().enumerate() {
                    // What covers several rows has enough space in most tables.
                    let Some(cell) = cell.as_ref().filter(|cell| cell.span.1 == 1) else {
                        continue;
                    };
                    let width = self.width(column, cell) - 2.0 * PAGE.beside;
                    let style = self.table.style(&PAGE, row, cell);
                    let layout = canvas.layout(cell.text.trim(), style, width, MOST_LINES);
                    height = height.max(layout.height + 2.0 * PAGE.above);
                }
            }
            tops[row + 1] = tops[row] + height;
        }
        tops
    }

    fn width(&self, column: usize, cell: &Cell) -> f32 {
        let columns = self.widths[column..].iter();
        columns.take(cell.span.0).sum()
    }

    /// Draws the cells that are in `visible`. The table begins at `x` and `y`.
    pub fn draw(&self, canvas: &mut Canvas, (x, y): (f32, f32), visible: Rect, theme: &Theme) {
        if self.table.has_head {
            // Its upper corners are round, and the lower ones are out of sight.
            let head = rect(visible.x, y, visible.width, self.tops[1]);
            canvas.clip(head, |canvas| {
                let area = rect(head.x, head.y, head.width, head.height + theme.inner);
                canvas.fill(area, theme.inner, theme.well);
            });
        }
        let first = self.tops.partition_point(|top| y + top <= visible.y);
        let last = self.tops.partition_point(|top| y + top < visible.bottom());
        // One that begins further above can cover rows down to here.
        let rows = self.table.rows.iter().enumerate();
        let begins = first.saturating_sub(1);
        let above = rows
            .clone()
            .take(begins)
            .skip(begins.saturating_sub(MOST_SPAN));
        let above = above.map(|(row, cells)| (row, cells, true));
        let rows = rows
            .take(last)
            .skip(begins)
            .map(|(row, cells)| (row, cells, false));
        for (row, cells, only_high) in above.chain(rows) {
            let top = y + self.tops[row];
            let mut left = x;
            for (column, cell) in cells.iter().enumerate() {
                let start = left;
                left += self.widths[column];
                let Some(cell) = cell else { continue };
                if only_high && self.tops[row + cell.span.1] + y <= visible.y {
                    continue;
                }
                let bottom = y + self.tops[row + cell.span.1];
                let area = rect(start, top, self.width(column, cell), bottom - top);
                if area.right() > visible.x && area.x < visible.right() {
                    self.draw_cell(canvas, (row, column), cell, area, theme);
                }
            }
        }
    }

    fn draw_cell(
        &self,
        canvas: &mut Canvas,
        (row, column): (usize, usize),
        cell: &Cell,
        area: Rect,
        theme: &Theme,
    ) {
        draw_lines(canvas, area, column > 0, row > 0, theme);
        let width = area.width - 2.0 * PAGE.beside;
        let style = self.table.style(&PAGE, row, cell);
        // As many lines as there is space for.
        let lines = ((area.height - 2.0 * PAGE.above) / style.line_height()).round() as u32;
        let layout = canvas.layout(cell.text.trim(), style, width, lines.clamp(1, MOST_LINES));
        let is_number = self.table.numbers[column] && cell.span.0 == 1;
        let x = match is_number {
            true => area.right() - PAGE.beside - layout.width,
            false => area.x + PAGE.beside,
        };
        let x = canvas.snap(rect(x, 0.0, 0.0, 0.0)).x;
        let y = area.y + ((area.height - layout.height) / 2.0).max(PAGE.above);
        canvas.draw_layout(&layout, x, y, theme.text);
    }
}

/// The lines between a cell and those before and above it.
fn draw_lines(canvas: &mut Canvas, area: Rect, before: bool, above: bool, theme: &Theme) {
    let line = canvas.crisp(1.0);
    let area = canvas.snap(area);
    if above {
        let top = rect(area.x, area.y, area.width, line);
        canvas.fill(top, 0.0, theme.divider);
    }
    if before {
        let left = rect(area.x, area.y, line, area.height);
        canvas.fill(left, 0.0, theme.divider);
    }
}

impl App {
    /// How many rows of a table an entry shows.
    pub fn table_rows(&self, table: &Table) -> usize {
        let most = self.frame.most_lines().0 as usize * 2 - 1;
        table.size().0.min(most)
    }

    /// Whether what is searched for can be seen in the part of a table that an entry shows.
    pub fn table_shows(
        &self,
        canvas: &mut Canvas,
        table: &Table,
        terms: &[String],
        width: f32,
    ) -> bool {
        let count = self.table_rows(table);
        let widths = table.widths(canvas, &LIST, width, count);
        table.rows[..count].iter().enumerate().any(|(row, cells)| {
            let mut x = 0.0;
            cells.iter().zip(&widths).any(|(cell, column)| {
                x += column;
                let Some(cell) = cell.as_ref().filter(|_| x <= width + 0.5) else {
                    return false;
                };
                let text = one_line(&cell.text);
                let found = find_terms(&text, terms);
                found.first().is_some_and(|(_, end)| {
                    let style = table.style(&LIST, row, cell);
                    let layout = canvas.layout(&text, style, column - 2.0 * LIST.beside, 1);
                    *end <= layout.shown.max(1) || layout.shown >= text.encode_utf16().count()
                })
            })
        })
    }

    /// The first rows of a table in an entry of the list.
    pub fn draw_table(&mut self, canvas: &mut Canvas, table: &Table, terms: &[String], area: Rect) {
        let theme = self.theme;
        let count = self.table_rows(table);
        let widths = table.widths(canvas, &LIST, area.width, count);
        canvas.fill(area, theme.inner, theme.well);
        canvas.clip(area, |canvas| {
            for (row, cells) in table.rows[..count].iter().enumerate() {
                let y = area.y + LIST_ROW * row as f32;
                let mut x = area.x;
                for (column, cell) in cells.iter().enumerate() {
                    if x >= area.right() {
                        break;
                    }
                    let start = x;
                    x += widths[column];
                    let Some(cell) = cell else { continue };
                    let place = rect(start, y, x - start, LIST_ROW);
                    draw_lines(canvas, place, column > 0, row > 0, &theme);
                    let is_head = row == 0 && table.has_head;
                    let color = if is_head { theme.secondary } else { theme.text };
                    let inner = rect(
                        start + LIST.beside,
                        y,
                        place.width - 2.0 * LIST.beside,
                        LIST_ROW,
                    );
                    let text = one_line(&cell.text);
                    let found = find_terms(&text, terms);
                    let style = table.style(&LIST, row, cell);
                    let layout = canvas.layout_with(&text, style, inner.width, 1, &found);
                    let x = match table.numbers[column] {
                        true => inner.right() - layout.width,
                        false => inner.x,
                    };
                    let x = canvas.snap(rect(x, 0.0, 0.0, 0.0)).x;
                    let y = y + (LIST_ROW - layout.height) / 2.0;
                    canvas.mark(&layout, x, y, &found, theme.found);
                    canvas.draw_layout(&layout, x, y, color);
                }
            }
        });
        canvas.stroke(area, theme.inner, theme.outline, 1.0);
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(table: &Table) -> Vec<Vec<&str>> {
        let text = |cell: &'_ Option<Cell>| cell.is_some();
        let rows = table.rows.iter();
        rows.map(|row| {
            row.iter()
                .map(|cell| {
                    if text(cell) {
                        cell.as_ref().unwrap().text.as_str()
                    } else {
                        "^"
                    }
                })
                .collect()
        })
        .collect()
    }

    #[test]
    fn cells_of_a_spreadsheet_become_a_table() {
        let copied =
            "姓名\t数量\t单价\r\n苹果\t12\t¥3.50\r\n\"两行\r\n的\"\"梨\"\"\"\t1,200\t-4%\r\n";
        let table = Table::from_text(copied, false, true).unwrap();
        assert_eq!(table.size(), (3, 3));
        assert_eq!(texts(&table)[2], ["两行\n的\"梨\"", "1,200", "-4%"]);
        assert_eq!(
            (table.has_head, &table.numbers[..]),
            (true, &[false, true, true][..])
        );
        // Empty cells at the start were cut off, and those at the end stay.
        let table = Table::from_text("b\t\r\na\t1\t2\r\n", false, true).unwrap();
        assert_eq!(texts(&table), [["", "b", ""], ["a", "1", "2"]]);
        // A title above several columns is a cell that covers them.
        let table = Table::from_text("标题\na\tb\tc\n1\t2\t3", false, true).unwrap();
        assert_eq!(texts(&table)[0], ["标题", "", ""]);
        // One row is only a table if it came from one.
        assert!(Table::from_text("a\tb\tc", false, true).is_some());
        assert!(Table::from_text("a\tb\tc", false, false).is_none());
        assert!(Table::from_text("甲方：某公司\t乙方：某公司", false, true).is_none());
        // A quote that ends within a cell does not surround it.
        let table = Table::from_text("\"a\" b\tc\nd\te", false, false).unwrap();
        assert_eq!(texts(&table)[0], ["\"a\" b", "c"]);
        // The end is missing, so the last row is shorter.
        assert!(Table::from_text("a\tb\nc\td\ne", true, false).is_some());
        assert!(Table::from_text("a\tb\nc\td\ne", false, false).is_none());
    }

    #[test]
    fn other_texts_with_tabs_are_no_tables() {
        for text in [
            "1.\t第一项\n2.\t第二项",
            "•\t一\n•\t二",
            "第一段\n\t缩进的一段\n又一段",
            "fn main() {\n\tprintln!();\n}",
            "a | b",
            "a | b\nc | d",
            "普通的文字\n没有表格",
        ] {
            assert_eq!(of_text(text, false, false), None, "{text}");
        }
        for text in [
            "要求如下：\n1.\t准时到达\n2.\t带上证件",
            "1.\t准时\n2.\t带证\n以上请遵守",
            "亲爱的同事：\n\t大家好，这是正文第一段。",
            "第一段\n\t缩进的一段\n又一段",
            "\t大家好\n\t第二段",
            "说明：\n姓名\t张三\n电话\t123",
        ] {
            assert_eq!(of_text(text, false, true), None, "{text}");
        }
        let code = "int\ta = 1;\nint\tb = 2;";
        assert!(Table::from_text(code, false, false).is_some());
        assert_eq!(of_text(code, false, false), None);
    }

    #[test]
    fn markdown_becomes_a_table() {
        let text = "| 名称 | `值` |\n|:---|---:|\n| **甲** | 1 \\| 2 |\n| 乙 |\n";
        let table = Table::from_text(text, false, false).unwrap();
        assert_eq!(texts(&table), [["名称", "值"], ["甲", "1 | 2"], ["乙", ""]]);
        assert!(table.has_head && table.rows[1][0].as_ref().unwrap().is_bold);
        assert!(Table::from_text("a | b\n--|--\n1 | 2", false, false).is_some());
        assert!(Table::from_text("|a|b|\n|--|--|\n文字", false, false).is_none());
        assert!(Table::from_text("|a|b|\n|--|\n|1|2|", false, false).is_none());
    }

    #[test]
    fn merged_cells_cover_others() {
        let cell = |text: &str, columns, rows| Cell {
            span: (columns, rows),
            ..Cell::new(text)
        };
        let table = Table::from_cells(
            vec![
                vec![cell("a", 2, 1), cell("b", 1, 2)],
                vec![cell("c", 1, 9), cell("d", 1, 1)],
                vec![cell("e", 1, 1)],
            ],
            false,
        )
        .unwrap();
        assert_eq!(
            texts(&table),
            [["a", "^", "b"], ["c", "d", "^"], ["^", "e", ""]]
        );
        // It ends with the table.
        assert_eq!(table.rows[1][0].as_ref().unwrap().span, (1, 2));
        assert_eq!(Table::from_cells(vec![vec![cell("a", 1, 1)]], false), None);
        // Columns in which nothing begins are none.
        let table = Table::from_cells(
            vec![
                vec![cell("a", 1, usize::MAX), cell("b", 1, 1)],
                vec![cell("合计", usize::MAX, 1)],
            ],
            false,
        )
        .unwrap();
        assert_eq!(texts(&table), [["a", "b"], ["^", "合计"]]);
        assert_eq!(table.rows[1][1].as_ref().unwrap().span, (1, 1));
        let row = || vec![cell("a", 1000, 1)];
        assert_eq!(Table::from_cells(vec![row(); 8000], false), None);
        // Many columns and many rows are not a table that anybody needs.
        let wide = std::iter::repeat_with(|| cell("a", 1, 1)).take(2000);
        let mut cells = vec![wide.collect()];
        assert_eq!(
            Table::from_cells(cells.clone(), false).unwrap().size(),
            (1, MOST_SPAN)
        );
        cells.extend(vec![vec![cell("a", 1, 1)]; 1000]);
        assert_eq!(Table::from_cells(cells, false), None);

        // Rows in which nothing begins are none, and they do not move the cells below them.
        let table = Table::from_cells(
            vec![
                vec![cell("a", 1, 2), cell("b", 1, 2)],
                vec![],
                vec![cell("c", 1, 3), cell("d", 1, 1)],
                vec![],
                vec![cell("e", 1, 1)],
            ],
            false,
        )
        .unwrap();
        assert_eq!(texts(&table), [["a", "b"], ["c", "d"], ["^", "e"]]);
        let spans = |row: &Vec<Option<Cell>>| row[0].as_ref().map(|cell| cell.span);
        let spans: Vec<_> = table.rows.iter().map(spans).collect();
        assert_eq!(spans, [Some((1, 1)), Some((1, 2)), None]);
        // A picture beside a text is not a table.
        let row = || vec![cell(" ", 1, 1), cell("张三", 1, 1)];
        assert_eq!(Table::from_cells(vec![row(), row()], false), None);
    }

    #[test]
    fn a_table_may_be_cut_off_within_quotes() {
        let row =
            |index| format!("{index}\t名称{index}\t\"第一行\n第二行\n\"\"第三行\"\"\n第四行\"\r\n");
        let text: String = (0..40).map(row).collect();
        for length in 200..400 {
            let text: String = text.chars().take(length).collect();
            let table = of_text(&text, true, true).unwrap();
            let expected = text.matches("名称").count();
            assert!(table.size().0.abs_diff(expected) <= 1, "{length}");
        }
        // A cell can also just begin with one.
        let text = "a\t\"b\nc\td\ne\tf";
        let table = of_text(text, true, false).unwrap();
        assert_eq!(texts(&table), [["a", "\"b"], ["c", "d"], ["e", "f"]]);
    }

    #[test]
    fn numbers_are_found_below_a_title() {
        let text = "销售表\n名称\t数量\t价格\n苹果\t1\t2.5\n梨\t2\t3";
        let table = of_text(text, false, true).unwrap();
        assert_eq!(table.numbers, [false, true, true]);
    }

    #[test]
    fn columns_share_the_space() {
        let fitted = |widths: &[f32]| {
            let mut widths = widths.to_vec();
            fit(&mut widths, 300.0, 100.0);
            widths.iter().map(|width| width.round()).collect::<Vec<_>>()
        };
        assert_eq!(fitted(&[50.0, 100.0]), [100.0, 200.0]);
        // Only the wide one becomes narrower.
        assert_eq!(fitted(&[80.0, 60.0, 900.0]), [80.0, 60.0, 160.0]);
        // Too many to fit: the table goes on to the right.
        assert_eq!(
            fitted(&[90.0, 400.0, 90.0, 90.0]),
            [90.0, 100.0, 90.0, 90.0]
        );
    }
}
