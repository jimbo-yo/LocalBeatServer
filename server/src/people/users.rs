//! Writing the users file (`user: device device…` lines). Reading it is
//! [crate::config::parse_users], the same code the server uses.

/// The header a new users file starts with.
pub const HEADER: &str = "# user: devices (localbeat-people user DEVICE USER). The music server reads it.";

/// `text` with `device` under `user` (None: under no one). The device leaves
/// any other line; a line left with no devices goes; comment lines, blank
/// lines, lines that aren't `user: …` and comments at the end of a line stay.
pub fn set_owner(text: &str, device: &str, user: Option<&str>) -> String {
    let mut out = Vec::new();
    let mut placed = false;
    for line in text.lines() {
        let (body, comment) = match line.find('#') {
            Some(i) => (&line[..i], Some(&line[i..])),
            None => (line, None),
        };
        let Some((name, list)) = body.split_once(':') else {
            out.push(line.to_string());
            continue;
        };
        let name = name.trim();
        let mut devices: Vec<&str> = list.split_whitespace().filter(|d| *d != device).collect();
        if Some(name) == user && !placed {
            devices.push(device);
            placed = true;
        }
        if devices.is_empty() {
            continue;
        }
        let mut kept = format!("{name}: {}", devices.join(" "));
        if let Some(c) = comment {
            kept.push_str("  ");
            kept.push_str(c);
        }
        out.push(kept);
    }
    if let (Some(user), false) = (user, placed) {
        out.push(format!("{user}: {device}"));
    }
    let mut text = out.join("\n");
    text.push('\n');
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse_users;

    #[test]
    fn moves_keep_comments_and_other_lines() {
        let text = "# who owns what\njim: a b  # Jim's\n\nnot a users line\nsam: c\n";
        let moved = set_owner(text, "b", Some("sam"));
        assert_eq!(moved, "# who owns what\njim: a  # Jim's\n\nnot a users line\nsam: c b\n");
        let gone = set_owner(&moved, "c", None);
        assert_eq!(gone, "# who owns what\njim: a  # Jim's\n\nnot a users line\nsam: b\n");
        let emptied = set_owner(&gone, "b", None);
        assert_eq!(emptied, "# who owns what\njim: a  # Jim's\n\nnot a users line\n", "a line with no devices goes");
        assert_eq!(set_owner("", "x", Some("new")), "new: x\n");
    }

    #[test]
    fn what_is_written_is_what_the_server_reads() {
        let mut text = format!("{HEADER}\n");
        for (device, user) in [("a", "jim"), ("b", "jim"), ("c", "sam"), ("b", "sam"), ("a", "jim")] {
            text = set_owner(&text, device, Some(user));
        }
        let read = parse_users(&text, "test");
        assert_eq!(read.len(), 3);
        assert_eq!(read["a"], "jim");
        assert_eq!(read["b"], "sam", "moved, not listed twice");
        assert_eq!(read["c"], "sam");
        let read = parse_users(&set_owner(&text, "c", None), "test");
        assert!(!read.contains_key("c"));
    }
}
