// SPDX-License-Identifier: GPL-3.0-only

//! Starting a desktop entry. The field handling follows libcosmic's
//! `DesktopEntryData` (MPL-2.0).

use std::borrow::Cow;
use std::path::Path;

use freedesktop_desktop_entry::DesktopEntry;

pub struct App {
    id: String,
    name: String,
    exec: Option<String>,
    actions: Vec<(String, String)>,
    path: Option<String>,
    working_directory: Option<String>,
    terminal: bool,
}

impl App {
    pub fn load(path: &Path) -> Option<Self> {
        let locales: &[String] = &[];
        let entry = DesktopEntry::from_path(path.to_path_buf(), Some(locales)).ok()?;
        let actions = entry
            .actions()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|action| {
                let name = entry.action_entry_localized(action, "Name", locales)?;
                let exec = entry.action_entry(action, "Exec")?;
                Some((name.into_owned(), exec.to_string()))
            })
            .collect();
        Some(Self {
            id: entry.appid.to_string(),
            name: entry
                .name(locales)
                .unwrap_or(Cow::Borrowed(&entry.appid))
                .into_owned(),
            exec: entry.exec().map(str::to_string),
            actions,
            path: entry.path.to_str().map(str::to_string),
            working_directory: entry.path().map(str::to_string),
            terminal: entry.terminal(),
        })
    }

    pub fn has_exec(&self) -> bool {
        self.exec.is_some()
    }
}

impl cosmic_launch::Executable for App {
    fn name(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.name)
    }

    fn appid(&self) -> Option<&str> {
        Some(&self.id)
    }

    fn exec(&self, action: Option<&str>) -> &str {
        match action {
            None => self.exec.as_deref().unwrap_or_default(),
            Some(action) => self
                .actions
                .iter()
                .find(|(name, _)| name == action)
                .map_or("", |(_, exec)| exec),
        }
    }

    fn path(&self) -> Option<&str> {
        self.path.as_deref()
    }

    fn working_directory(&self) -> Option<&str> {
        self.working_directory.as_deref()
    }

    fn is_terminal(&self) -> bool {
        self.terminal
    }
}

#[cfg(test)]
mod tests {
    use cosmic_launch::Executable;

    use super::*;

    #[test]
    fn an_entry_gives_its_command_and_actions() {
        let file = std::env::temp_dir().join(format!("launcher-{}.desktop", std::process::id()));
        std::fs::write(
            &file,
            "[Desktop Entry]\nType=Application\nName=Editor\nExec=editor %F\nPath=/srv\n\
             Actions=new;\n\n[Desktop Action new]\nName=New Window\nExec=editor --new\n",
        )
        .unwrap();
        let app = App::load(&file);
        std::fs::remove_file(&file).unwrap();
        let app = app.expect("a readable entry");
        assert_eq!(app.name(), "Editor");
        assert_eq!(app.exec(None), "editor %F");
        assert_eq!(app.exec(Some("New Window")), "editor --new");
        assert_eq!(app.exec(Some("missing")), "");
        assert_eq!(app.working_directory(), Some("/srv"));
    }
}
