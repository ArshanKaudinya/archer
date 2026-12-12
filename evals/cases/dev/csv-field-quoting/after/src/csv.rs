/// One CSV row from `fields`, without a line ending.
pub fn row(fields: &[&str]) -> String {
    fields.iter().map(|field| quote(field)).collect::<Vec<_>>().join(",")
}

fn quote(field: &str) -> String {
    if field.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::row;

    #[test]
    fn plain_fields_are_joined_with_commas() {
        assert_eq!(row(&["a", "b"]), "a,b");
    }

    #[test]
    fn a_field_with_a_comma_is_quoted() {
        assert_eq!(row(&["a,b", "c"]), "\"a,b\",c");
    }

    #[test]
    fn quotes_inside_a_field_are_doubled() {
        assert_eq!(row(&["say \"hi\"", "x"]), "\"say \"\"hi\"\"\",x");
    }

    #[test]
    fn a_field_with_a_line_break_is_quoted() {
        assert_eq!(row(&["two\nlines"]), "\"two\nlines\"");
    }
}
