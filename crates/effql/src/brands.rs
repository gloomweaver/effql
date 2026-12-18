//! Names for branded types.
//!
//! Key brands come from single-column primary keys: `users.id` becomes
//! `UserId`, and every foreign key that references it gets the same brand.
//! Domain brands come from `CREATE DOMAIN`: `email` becomes `Email`.

use std::collections::BTreeMap;

use crate::describe::KeyRef;

/// `UserId` for `users.id`, `CountryCode` for `countries.code`, `UserId`
/// for `users.user_id`. `brand_names` keys: `table.column` or
/// `schema.table.column`.
pub fn key_brand(key: &KeyRef, names: &BTreeMap<String, String>) -> String {
    let full = format!("{}.{}.{}", key.schema, key.table, key.column);
    let short = format!("{}.{}", key.table, key.column);
    if let Some(name) = names.get(&full).or_else(|| names.get(&short)) {
        return name.clone();
    }
    let singular = singularize(&key.table);
    let column = key
        .column
        .strip_prefix(&format!("{singular}_"))
        .unwrap_or(&key.column);
    format!("{}{}", pascal(&singular), pascal(column))
}

/// `Email` for domain `email`; `brand_names` keys: the domain name.
pub fn domain_brand(domain: &str, names: &BTreeMap<String, String>) -> String {
    names.get(domain).cloned().unwrap_or_else(|| pascal(domain))
}

pub fn pascal(value: &str) -> String {
    value
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect()
}

/// English plural to singular for table names, good enough for the common cases.
pub fn singularize(word: &str) -> String {
    // Only the last snake_case segment is plural: order_items -> order_item.
    let (head, last) = match word.rfind('_') {
        Some(index) => (&word[..=index], &word[index + 1..]),
        None => ("", word),
    };
    let lower = last.to_ascii_lowercase();
    let irregular = [
        ("people", "person"),
        ("children", "child"),
        ("men", "man"),
        ("women", "woman"),
        ("mice", "mouse"),
        ("data", "data"),
        ("media", "media"),
        ("news", "news"),
        ("series", "series"),
        ("status", "status"),
        ("address", "address"),
    ];
    let singular = if let Some((_, one)) = irregular.iter().find(|(many, _)| *many == lower) {
        (*one).to_owned()
    } else if let Some(stem) = lower.strip_suffix("ies").filter(|s| !s.is_empty()) {
        format!("{stem}y")
    } else if ["sses", "shes", "ches", "xes", "zes", "uses"]
        .iter()
        .any(|suffix| lower.ends_with(suffix))
    {
        lower[..lower.len() - 2].to_owned()
    } else if lower.ends_with("ss") || lower.ends_with("us") || lower.ends_with("is") {
        lower
    } else if let Some(stem) = lower.strip_suffix('s').filter(|s| !s.is_empty()) {
        stem.to_owned()
    } else {
        lower
    };
    format!("{head}{singular}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(table: &str, column: &str) -> KeyRef {
        KeyRef {
            schema: "public".into(),
            table: table.into(),
            column: column.into(),
            type_name: "uuid".into(),
        }
    }

    #[test]
    fn names_key_brands() {
        let none = BTreeMap::new();
        assert_eq!(key_brand(&key("users", "id"), &none), "UserId");
        assert_eq!(key_brand(&key("users", "user_id"), &none), "UserId");
        assert_eq!(key_brand(&key("countries", "code"), &none), "CountryCode");
        assert_eq!(key_brand(&key("order_items", "id"), &none), "OrderItemId");
        assert_eq!(key_brand(&key("people", "id"), &none), "PersonId");
        assert_eq!(key_brand(&key("boxes", "id"), &none), "BoxId");
        assert_eq!(key_brand(&key("addresses", "id"), &none), "AddressId");
        assert_eq!(key_brand(&key("user", "id"), &none), "UserId");

        let mut names = BTreeMap::new();
        names.insert("people.id".to_owned(), "HumanId".to_owned());
        assert_eq!(key_brand(&key("people", "id"), &names), "HumanId");
        names.insert("public.people.id".to_owned(), "PublicHumanId".to_owned());
        assert_eq!(key_brand(&key("people", "id"), &names), "PublicHumanId");
    }

    #[test]
    fn names_domain_brands() {
        let mut names = BTreeMap::new();
        assert_eq!(domain_brand("email", &names), "Email");
        assert_eq!(domain_brand("positive_int", &names), "PositiveInt");
        names.insert("email".to_owned(), "EmailAddress".to_owned());
        assert_eq!(domain_brand("email", &names), "EmailAddress");
    }
}
