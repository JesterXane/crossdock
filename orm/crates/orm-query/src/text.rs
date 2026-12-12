//! Positions inside a text kept between backticks: a byte offset in the text becomes a line and column of the
//! schema file (wiki ORM-Schema-Format, "Query checking": spans are offset from the opening backtick).

use orm_schema::Pos;
use orm_schema::ast::QueryText;

/// The schema-file position of byte `offset` of `qt`'s text. An offset past the end is clamped to the end.
pub fn pos(qt: &QueryText, offset: usize) -> Pos {
    let open = qt.loc.0;
    let offset = offset.min(qt.text.len());
    let before = &qt.text.as_bytes()[..offset];
    match before.iter().rposition(|&b| b == b'\n') {
        // On the backtick's line: one column after it, then the bytes before.
        None => Pos::new(open.line, open.column + 1 + offset as u32),
        Some(nl) => {
            let lines = before.iter().filter(|&&b| b == b'\n').count() as u32;
            Pos::new(open.line + lines, (offset - nl) as u32)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orm_schema::ast::Loc;

    fn qt(text: &str) -> QueryText {
        QueryText {
            text: text.into(),
            loc: Loc(Pos::new(5, 10)),
        }
    }

    #[test]
    fn offsets_map_to_lines_and_columns() {
        let t = qt("ab\n  cd\r\nef");
        assert_eq!(pos(&t, 0), Pos::new(5, 11));
        assert_eq!(pos(&t, 1), Pos::new(5, 12));
        assert_eq!(pos(&t, 3), Pos::new(6, 1));
        assert_eq!(pos(&t, 5), Pos::new(6, 3));
        assert_eq!(pos(&t, 9), Pos::new(7, 1));
        assert_eq!(pos(&t, 99), Pos::new(7, 3));
    }
}
