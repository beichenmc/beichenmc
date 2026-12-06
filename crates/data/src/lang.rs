//! Vanilla `en_us` translation table, loaded at runtime from `en_us.json`.

/// The `en_us` template for a translation key (`%s`, `%1$s`, … placeholders
/// unexpanded), or `None` when vanilla has no such key.
pub fn en_us(key: &str) -> Option<&'static str> {
    let lang = &crate::blob::store().lang;
    lang.binary_search_by(|(k, _)| (*k).cmp(key)).ok().map(|i| lang[i].1)
}

#[cfg(test)]
mod tests {
    use super::en_us;

    #[test]
    fn looks_up_vanilla_templates() {
        assert_eq!(en_us("commands.give.success.single"), Some("Gave %s %s to %s"));
        assert_eq!(en_us("chat.square_brackets"), Some("[%s]"));
        assert_eq!(en_us("item.minecraft.diamond_sword"), Some("Diamond Sword"));
    }

    #[test]
    fn unknown_keys_are_none() {
        assert_eq!(en_us("no.such.key"), None);
        assert_eq!(en_us(""), None);
    }
}
