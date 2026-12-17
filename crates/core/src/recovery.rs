//! The recovery sheet: everything needed to get the files back when this PC is gone.
//! Passwords are deliberately not on it, only where each one is needed.

use lifeboat_engine::model::*;
use lifeboat_engine::util::hostname;

/// The recovery sheet: a page to print and keep away from the computer. It says where
/// every backup is and how to get the files back on a new computer.
pub fn sheet(jobs: &[(&Job, Option<&Destination>)]) -> String {
    let mut s = format!(
        "LIFEBOAT RECOVERY SHEET\n{} · written {}\n\nKeep this away from this PC: printed, or on your phone.\n\n\
         TO GET YOUR FILES BACK ON A NEW PC\n\
         1. Install Lifeboat and open it.\n\
         2. Places > Add a place: enter the place exactly as written below.\n\
         3. Choose \"Find backups here\" on that place, then \"Recover\".\n\
         4. Files > pick a moment > restore what you need.\n\n",
        hostname(),
        chrono::Local::now().format("%d %B %Y")
    );
    for (j, d) in jobs {
        s.push_str(&format!("{}\n", j.name.to_uppercase()));
        s.push_str(&format!("  Backs up    {}\n", if j.kind == JobKind::EntireComputer { "the whole computer".into() } else { j.sources.join("\n              ") }));
        if let Some(d) = d {
            s.push_str(&format!("  Kept on     {} ({}): {}\n", d.name, d.kind.label().to_lowercase(), d.describe()));
            s.push_str(&format!("  Folder      {}/{}\n", d.folder, j.id));
            if d.kind == DestKind::Smb {
                s.push_str(&format!("  Sign in as  {}\n", if d.username.is_empty() { "guest" } else { &d.username }));
            }
        }
        s.push_str(&if j.encrypted {
            format!(
                "  Encrypted   YES: without the password these backups cannot be opened{}\n",
                if j.password_hint.is_empty() { String::new() } else { format!("\n  Hint        {}", j.password_hint) }
            )
        } else {
            "  Encrypted   no\n".to_string()
        });
        s.push('\n');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sheet_names_the_place_and_warns_about_the_password() {
        let d = Destination { name: "NAS".into(), kind: DestKind::Smb, server: "//nas/b".into(), username: "me".into(), ..Default::default() };
        let j = Job { id: "abc".into(), name: "Home".into(), sources: vec!["/home/me".into()], encrypted: true, password_hint: "the usual".into(), ..Default::default() };
        let s = sheet(&[(&j, Some(&d))]);
        for want in ["//nas/b", "Lifeboat/abc", "Sign in as  me", "YES", "the usual"] {
            assert!(s.contains(want), "{want} missing:\n{s}");
        }
    }
}
