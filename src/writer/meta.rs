//! Port of `Services\MetaBuilder`. The uniqueness check's reads are done by
//! the caller (db::meta_others), so this stays pure.

use crate::php;
use crate::writer::text;

/// `MetaBuilder::title`: "Game name - Primary tag Sex Game", the name cut at
/// a word boundary to fit `max`.
pub fn title(name: &str, tag: Option<&str>, max: usize) -> String {
    let tag = match tag {
        Some(t) if !t.is_empty() && t != "0" => t,
        _ => "Adult",
    };
    let suffix = format!(" - {}", php::trim(&format!("{tag} Sex Game")));
    if php::mb_len(name) + php::mb_len(&suffix) <= max {
        return format!("{name}{suffix}");
    }
    let room = max as i64 - php::mb_len(&suffix) as i64;
    let mut cut = php::mb_prefix(name, room.max(1) as usize);
    // mb_strrpos: the character index of the last space.
    if let Some(pos) = cut.chars().collect::<Vec<_>>().iter().rposition(|c| *c == ' ') {
        if pos > 8 {
            cut = php::mb_prefix(&cut, pos);
        }
    }
    format!("{}{suffix}", cut.trim_end_matches([' ', ',', '-']))
}

/// `MetaBuilder::lengthProblem`.
pub fn length_problem(desc: &str, min: i64, max: i64) -> Option<String> {
    let len = php::mb_len(desc) as i64;
    if len < min {
        Some(format!("It is only {len} characters. It must be {min} to {max}."))
    } else if len > max {
        Some(format!("It is {len} characters. It must be {min} to {max}."))
    } else {
        None
    }
}

/// `MetaBuilder::uniqueness`'s verdict, from the other meta descriptions the
/// caller read. Returns the problem, or None when it is unique.
pub fn uniqueness(desc: &str, description_text: Option<&str>, others: &[String], similarity_max: f64, vs_text_max: f64) -> Option<String> {
    let norm = php::lower(php::trim(desc));
    let mut closest: f64 = 0.0;
    for other in others {
        if php::lower(php::trim(other)) == norm {
            return Some("It is identical to another meta description.".into());
        }
        closest = closest.max(text::overlap(desc, other));
    }
    if closest > similarity_max {
        return Some("It is too similar to another game's meta description.".into());
    }
    if let Some(t) = description_text.filter(|t| !t.is_empty() && *t != "0") {
        if text::overlap(desc, t) > vs_text_max {
            return Some("It reuses wording from the description text.".into());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_fits_or_cuts_at_a_word() {
        assert_eq!(title("Le Desir", Some("Romance"), 55), "Le Desir - Romance Sex Game");
        assert_eq!(title("A", None, 55), "A - Adult Sex Game");
        let t = title("The Extraordinarily Long Adventures of Someone Somewhere", Some("Fantasy"), 55);
        assert_eq!(t, "The Extraordinarily Long Adventures - Fantasy Sex Game");
        assert!(php::mb_len(&t) <= 55);
    }
}
