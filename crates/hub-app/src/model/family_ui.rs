use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use chrono::DateTime;
use hub_core::avatar_flags::{self, AvatarFlag, ListSort, ListedAvatar};
use hub_core::db::Db;
use hub_core::family::{self, FamilyNode, FamilyRow, FamilyVersion};
use hub_core::levels::Level;
use hub_core::queries::{self, AvatarView};
use hub_core::{Error, Result};
use rusqlite::{Transaction, TransactionBehavior};
use slint::{ComponentHandle, Model, SharedString};

use super::folder_ui::model;
use super::{report_error, ui_level, wear_time, Catalog};
use crate::{
    AppWindow, CatalogPane, FamilyChoice, FamilyEditorRow, FamilyTreeRow, ListRow, ToastKind,
};

const RELATIONS: [&str; 5] = [
    "version of",
    "recording twin of",
    "clone of",
    "colourway of",
    "built on base",
];

pub(super) struct FamilyView {
    pub title: String,
    pub rows: Vec<FamilyTreeRow>,
}

impl FamilyView {
    pub fn read(db: &Db, avatar: &str) -> Result<Self> {
        let tree = family::family_tree(db, avatar)?;
        let root = tree
            .nodes
            .first()
            .ok_or_else(|| Error::Other("Family is unavailable".into()))?;
        let title = match root.family.as_ref().and_then(|row| row.base.as_deref()) {
            Some(base) if base.ends_with(" base") => base.to_owned(),
            Some(base) => format!("{base} base"),
            None => "Family".into(),
        };
        let mut children: HashMap<&str, Vec<&FamilyNode>> = HashMap::new();
        for node in &tree.nodes {
            if let Some(parent) = node
                .family
                .as_ref()
                .and_then(|row| row.parent_id.as_deref())
            {
                children.entry(parent).or_default().push(node);
            }
        }
        let mut rows = Vec::new();
        append_branch(root, avatar, 0, &children, &mut rows);
        Ok(Self { title, rows })
    }

    pub fn show(self, app: &AppWindow) {
        app.set_family_title(self.title.into());
        app.set_family_tree_rows(model(self.rows));
    }
}

fn append_branch(
    node: &FamilyNode,
    selected: &str,
    depth: i32,
    children: &HashMap<&str, Vec<&FamilyNode>>,
    rows: &mut Vec<FamilyTreeRow>,
) {
    let avatar_id = node.avatar_id.as_str();
    let relation = node.family.as_ref().and_then(|row| row.relation.as_deref());
    let detail = match relation {
        Some("version of") => "Version",
        Some("recording twin of") => "Recording twin",
        Some("clone of") => "Clone",
        Some("colourway of") => "Colourway",
        Some("built on base") => "Built on base",
        Some(other) => other,
        None if depth == 0 => avatar_id,
        None => "Related avatar",
    };
    rows.push(FamilyTreeRow {
        avatar_id: avatar_id.into(),
        title: node.name.as_str().into(),
        detail: detail.into(),
        depth,
        ..FamilyTreeRow::default()
    });
    let children_of_node = children
        .get(avatar_id)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut placed = HashSet::new();
    // The base's history is always visible. Selecting a related avatar also expands its history.
    if depth == 0 || selected == avatar_id {
        for version in node.versions.iter().rev() {
            rows.push(version_row(avatar_id, version, depth + 1));
            for child in children_of_node.iter().filter(|child| {
                child.family.as_ref().and_then(|row| row.version.as_deref())
                    == Some(version.version.as_str())
            }) {
                placed.insert(child.avatar_id.as_str());
                append_branch(child, selected, depth + 2, children, rows);
            }
        }
    }
    for child in children_of_node {
        if !placed.contains(child.avatar_id.as_str()) {
            append_branch(child, selected, depth + 1, children, rows);
        }
    }
}

fn version_row(avatar_id: &str, version: &FamilyVersion, depth: i32) -> FamilyTreeRow {
    let date =
        |ms| DateTime::from_timestamp_millis(ms).map(|time| time.format("%Y-%m-%d").to_string());
    let span = match (
        version.first_ms.and_then(date),
        version.last_ms.and_then(date),
    ) {
        (Some(first), Some(last)) if first != last => format!("{first} – {last}"),
        (Some(day), _) | (None, Some(day)) => day,
        (None, None) => version.release_date.clone().unwrap_or_default(),
    };
    FamilyTreeRow {
        avatar_id: avatar_id.into(),
        title: version.name.as_deref().unwrap_or(&version.version).into(),
        version: version.version.as_str().into(),
        date: span.into(),
        detail: version.title.as_deref().unwrap_or_default().into(),
        depth,
    }
}

pub(super) fn editor_rows(row: &FamilyRow) -> [FamilyEditorRow; 8] {
    [
        ("base", "Base", &row.base),
        ("version", "Version", &row.version),
        ("outfit", "Outfit", &row.outfit),
        ("colourway", "Colourway", &row.colourway),
        ("project", "Project", &row.project),
        ("notes", "Notes", &row.notes),
        ("parent_id", "Parent", &row.parent_id),
        ("relation", "Relation", &row.relation),
    ]
    .map(|(key, label, value)| FamilyEditorRow {
        key: key.into(),
        label: label.into(),
        value: value.as_deref().unwrap_or_default().into(),
        edited: row.typed.iter().any(|field| field == key),
    })
}

pub(super) fn edit_field(db: &Db, avatar: &str, key: &str, value: &str) -> Result<()> {
    let value = value.trim();
    let value = (!value.is_empty()).then_some(value);
    let tx = Transaction::new_unchecked(&db.conn, TransactionBehavior::Immediate)?;
    if !queries::avatar_is_listed(db, avatar)? {
        return Err(Error::Other("Avatar is unavailable".into()));
    }
    match (key, value) {
        ("parent_id", Some(parent)) => {
            if !queries::avatar_is_listed(db, parent)? {
                return Err(Error::Other("Choose a known avatar as the parent".into()));
            }
            let mut seen = HashSet::from([avatar.to_owned()]);
            let mut next = Some(parent.to_owned());
            while let Some(id) = next {
                if !seen.insert(id.clone()) {
                    return Err(Error::Other(
                        "This parent would create a family cycle".into(),
                    ));
                }
                next = family::family_of(db, &id)?.and_then(|row| row.parent_id);
            }
        }
        ("relation", Some(relation)) if !RELATIONS.contains(&relation) => {
            return Err(Error::Other("Choose a listed family relation".into()));
        }
        _ => (),
    }
    family::set_family_field(db, avatar, key, value)?;
    tx.commit()?;
    Ok(())
}

struct Editor {
    fields: [FamilyEditorRow; 8],
    parents: Vec<FamilyChoice>,
    relations: Vec<FamilyChoice>,
}

impl Editor {
    fn read(db: &Db, dir: &Path, avatar: &str) -> Result<Self> {
        let row = family::family_of(db, avatar)?.unwrap_or_default();
        let mut parents = vec![choice("", "None")];
        parents.extend(
            queries::avatars(db, AvatarView::All, dir)?
                .into_iter()
                .filter(|card| card.id != avatar)
                .map(|card| choice(&card.id, &card.name)),
        );
        if let Some(parent) = row.parent_id.as_deref() {
            if !parents.iter().any(|entry| entry.id == parent) {
                parents.push(choice(parent, parent));
            }
        }
        let mut relations = vec![choice("", "None")];
        relations.extend(RELATIONS.map(|relation| choice(relation, relation)));
        if let Some(relation) = row
            .relation
            .as_deref()
            .filter(|relation| !RELATIONS.contains(relation))
        {
            relations.push(choice(relation, relation));
        }
        Ok(Self {
            fields: editor_rows(&row),
            parents,
            relations,
        })
    }

    fn show(self, app: &AppWindow) {
        app.set_family_fields(model(self.fields));
        app.set_family_parent_labels(model(
            self.parents.iter().map(|choice| choice.title.clone()),
        ));
        app.set_family_relation_labels(model(
            self.relations.iter().map(|choice| choice.title.clone()),
        ));
        app.set_family_parent_choices(model(self.parents));
        app.set_family_relation_choices(model(self.relations));
    }
}

pub(super) fn show_lists(app: &AppWindow, lists: avatar_flags::AvatarLists) {
    app.set_list_counts(model([
        lists.unplaced.len() as i32,
        lists.ignored.len() as i32,
        lists.cleanup.len() as i32,
    ]));
    let mut list = match app.get_list_view() {
        1 => lists.ignored,
        2 => lists.cleanup,
        _ => lists.unplaced,
    };
    let sort = match app.get_list_sort() {
        1 => ListSort::MostUsed,
        2 => ListSort::LeastUsed,
        _ => ListSort::Name,
    };
    avatar_flags::sort_list(&mut list, sort);
    app.set_list_rows(model(list.iter().map(list_row)));
}

fn list_row(avatar: &ListedAvatar) -> ListRow {
    ListRow {
        id: avatar.id.as_str().into(),
        title: avatar.name.as_str().into(),
        detail: if avatar.wear_ms > 0 {
            format!("{} worn", wear_time(avatar.wear_ms, ""))
        } else {
            "never worn".into()
        }
        .into(),
    }
}

fn choice(id: &str, title: &str) -> FamilyChoice {
    FamilyChoice {
        id: id.into(),
        title: title.into(),
    }
}

impl Catalog {
    pub(super) fn bind_family(self: &Arc<Self>, app: &AppWindow) {
        let weak = app.as_weak();
        app.on_family_choice_index(move |parent, value| {
            weak.upgrade()
                .and_then(|app| {
                    let choices = if parent {
                        app.get_family_parent_choices()
                    } else {
                        app.get_family_relation_choices()
                    };
                    choices.iter().position(|choice| choice.id == value)
                })
                .unwrap_or(0) as i32
        });
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_open_family(move || {
            if let Some(app) = weak.upgrade() {
                if ui_level(&app) < Level::Everything || app.get_avatar_info().card.id.is_empty() {
                    return;
                }
                if app.get_catalog_pane() == CatalogPane::Family {
                    return;
                }
                app.set_family_title("".into());
                app.set_family_tree_rows(model([]));
                app.set_catalog_pane(CatalogPane::Family);
                data.refresh_family(&app);
            }
        });
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_open_family_editor(move || {
            if let Some(app) = weak.upgrade() {
                let avatar = app.get_avatar_info().card.id;
                data.open_family_editor(&app, avatar);
            }
        });
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_choose_unplaced(move |avatar| {
            if let Some(app) = weak.upgrade() {
                if ui_level(&app) < Level::Everything || app.get_family_edit_busy() {
                    return;
                }
                data.select_avatar(&app, avatar.to_string());
                data.open_family_editor(&app, avatar);
            }
        });
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_open_unplaced(move || {
            if let Some(app) = weak
                .upgrade()
                .filter(|app| ui_level(app) >= Level::Standard)
            {
                app.set_catalog_pane(CatalogPane::Unplaced);
                data.refresh_unplaced(&app);
            }
        });
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_change_list(move |view, sort| {
            if let Some(app) = weak
                .upgrade()
                .filter(|app| ui_level(app) >= Level::Standard)
            {
                app.set_list_view(view.clamp(0, 2));
                app.set_list_sort(sort.clamp(0, 2));
                data.refresh_unplaced(&app);
            }
        });
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_flag_avatar(move |avatar, flag| {
            let Some(app) = weak.upgrade() else { return };
            if ui_level(&app) < Level::Standard || app.get_list_busy() {
                return;
            }
            app.set_list_busy(true);
            let (avatar, flag) = (avatar.to_string(), AvatarFlag::parse(&flag));
            data.run(
                &app,
                Box::new(move |db, _| avatar_flags::set_flag(db, &avatar, flag)),
                |data, app, result| {
                    app.set_list_busy(false);
                    match result {
                        Ok(()) => {
                            data.refresh_unplaced(&app);
                            // Unsorted's count and contents change too.
                            data.reload_view(&app);
                        }
                        Err(error) => report_error(&error),
                    }
                },
            );
        });
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_save_family_field(move |index, value| {
            if let Some(app) = weak.upgrade() {
                data.save_family_field(&app, index, value.to_string());
            }
        });
    }

    pub(super) fn refresh_family(self: &Arc<Self>, app: &AppWindow) {
        let avatar = app.get_selected_avatar();
        if app.get_catalog_pane() != CatalogPane::Family || avatar.is_empty() {
            return;
        }
        app.set_family_loading(true);
        let target = avatar.to_string();
        self.run(
            app,
            Box::new(move |db, _| FamilyView::read(db, &target)),
            move |_, app, result| {
                if app.get_selected_avatar() != avatar
                    || app.get_catalog_pane() != CatalogPane::Family
                {
                    return;
                }
                app.set_family_loading(false);
                match result {
                    Ok(view) => view.show(&app),
                    Err(error) => {
                        app.set_family_title("Family unavailable".into());
                        app.set_family_tree_rows(model([]));
                        show_error(&app, error);
                    }
                }
            },
        );
    }

    pub(super) fn refresh_unplaced(self: &Arc<Self>, app: &AppWindow) {
        if ui_level(app) < Level::Standard {
            return;
        }
        self.run(
            app,
            Box::new(|db, _| avatar_flags::avatar_lists(db)),
            |_, app, result| match result {
                Ok(lists) => show_lists(&app, lists),
                Err(error) => report_error(&error),
            },
        );
    }

    fn open_family_editor(self: &Arc<Self>, app: &AppWindow, avatar: SharedString) {
        if ui_level(app) < Level::Everything || app.get_family_edit_busy() || avatar.is_empty() {
            return;
        }
        app.set_family_edit_busy(true);
        let target = avatar.to_string();
        self.run(
            app,
            Box::new(move |db, dir| Editor::read(db, dir, &target)),
            move |_, app, result| {
                app.set_family_edit_busy(false);
                if ui_level(&app) < Level::Everything || app.get_selected_avatar() != avatar {
                    return;
                }
                match result {
                    Ok(editor) => {
                        editor.show(&app);
                        app.set_family_edit_open(true);
                    }
                    Err(error) => show_error(&app, error),
                }
            },
        );
    }

    fn save_family_field(self: &Arc<Self>, app: &AppWindow, index: i32, value: String) {
        if ui_level(app) < Level::Everything
            || app.get_family_edit_busy()
            || !app.get_family_edit_open()
        {
            return;
        }
        let index = index as usize;
        let Some(row) = app.get_family_fields().row_data(index) else {
            return;
        };
        let avatar = app.get_selected_avatar();
        let target = avatar.to_string();
        if target.is_empty() {
            return;
        }
        app.set_family_edit_busy(true);
        app.set_family_edit_index(index as i32);
        self.run(
            app,
            Box::new(move |db, _| {
                edit_field(db, &target, row.key.as_str(), &value)?;
                let row = family::family_of(db, &target)?.unwrap_or_default();
                Ok((editor_rows(&row)[index].clone(), read_line(db, &target)?))
            }),
            move |data, app, result| {
                app.set_family_edit_busy(false);
                app.set_family_edit_index(-1);
                match result {
                    Ok((row, line)) => {
                        if app.get_selected_avatar() == avatar {
                            app.get_family_fields().set_row_data(index, row);
                            app.set_family_line(line.into());
                            data.refresh_family(&app);
                        }
                        data.refresh_unplaced(&app);
                        data.refresh_live(&app);
                    }
                    Err(error) if ui_level(&app) == Level::Everything => show_error(&app, error),
                    Err(error) => report_error(&error),
                }
            },
        );
    }
}

pub(super) fn read_line(db: &Db, avatar: &str) -> Result<String> {
    Ok(family::family_line(db, avatar)?.join(" › "))
}

fn show_error(app: &AppWindow, error: Error) {
    app.invoke_show_toast(error.to_string().into(), ToastKind::Error);
}
