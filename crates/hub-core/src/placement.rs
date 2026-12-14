use crate::db::Db;
use crate::family::family_of;
use crate::names::normalize_name;
use crate::queries::AVATAR_ROWS;
use crate::Result;

/// Listed avatars with no family placement, including avatars absent from upload records.
pub fn unplaced_avatars(db: &Db) -> Result<Vec<(String, String)>> {
    let mut query = db.conn.prepare_cached(&format!(
        "{AVATAR_ROWS} SELECT id, name FROM avatar_rows WHERE listed ORDER BY name, id"
    ))?;
    let mut rows = query.query([None::<&str>])?;
    let mut unplaced = Vec::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        if is_unplaced(db, &id)? {
            let name: String = row.get(1)?;
            unplaced.push((id, normalize_name(&name)));
        }
    }
    Ok(unplaced)
}

pub(crate) fn is_unplaced(db: &Db, id: &str) -> Result<bool> {
    Ok(family_of(db, id)?.is_none_or(|row| {
        row.base.is_none()
            && row.version.is_none()
            && row.outfit.is_none()
            && row.colourway.is_none()
            && row.parent_id.is_none()
            && row.relation.is_none()
    }))
}
