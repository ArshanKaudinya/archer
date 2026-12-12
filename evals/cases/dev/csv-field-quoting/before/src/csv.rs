/// One CSV row from `fields`, without a line ending.
pub fn row(fields: &[&str]) -> String {
    fields.iter().map(|field| quote(field)).collect::<Vec<_>>().join(",")
}

fn quote(field: &str) -> String {
    if field.contains(',') {
        format!("\"{field}\"")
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
}
