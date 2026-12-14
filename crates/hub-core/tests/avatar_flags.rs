use hub_core::avatar_flags::{
    avatar_lists, flag_of, hidden_ids, set_flag, sort_list, AvatarFlag, ListSort, ListedAvatar,
};
use hub_core::db::Db;
use hub_core::folders::unsorted_avatars;

fn db_with(avatars: &[(&str, &str)]) -> Db {
    let db = Db::open_in_memory().unwrap();
    for (id, name) in avatars {
        db.conn
            .execute(
                "INSERT INTO avatar (id, name, owned) VALUES (?1, ?2, 1)",
                [id, name],
            )
            .unwrap();
    }
    db
}

#[test]
fn set_change_and_clear_flag() {
    let db = db_with(&[("avtr_a", "A")]);
    assert_eq!(flag_of(&db, "avtr_a").unwrap(), None);
    set_flag(&db, "avtr_a", Some(AvatarFlag::Ignored)).unwrap();
    assert_eq!(flag_of(&db, "avtr_a").unwrap(), Some(AvatarFlag::Ignored));
    set_flag(&db, "avtr_a", Some(AvatarFlag::Cleanup)).unwrap();
    assert_eq!(flag_of(&db, "avtr_a").unwrap(), Some(AvatarFlag::Cleanup));
    set_flag(&db, "avtr_a", None).unwrap();
    assert_eq!(flag_of(&db, "avtr_a").unwrap(), None);
    assert!(hidden_ids(&db).unwrap().is_empty());
}

#[test]
fn flagged_avatars_leave_unplaced_and_unsorted() {
    let db = db_with(&[("avtr_a", "A"), ("avtr_b", "B"), ("avtr_c", "C")]);
    set_flag(&db, "avtr_b", Some(AvatarFlag::Ignored)).unwrap();
    set_flag(&db, "avtr_c", Some(AvatarFlag::Cleanup)).unwrap();

    let lists = avatar_lists(&db).unwrap();
    let ids = |list: &[ListedAvatar]| list.iter().map(|a| a.id.clone()).collect::<Vec<_>>();
    assert_eq!(ids(&lists.unplaced), ["avtr_a"]);
    assert_eq!(ids(&lists.ignored), ["avtr_b"]);
    assert_eq!(ids(&lists.cleanup), ["avtr_c"]);
    assert_eq!(lists.ignored[0].name, "B");

    let unsorted = unsorted_avatars(&db, 1_000).unwrap();
    assert_eq!(unsorted, ["avtr_a"]);

    set_flag(&db, "avtr_b", None).unwrap();
    assert_eq!(unsorted_avatars(&db, 1_000).unwrap(), ["avtr_a", "avtr_b"]);
}

#[test]
fn sorts_by_name_most_and_least_used() {
    let avatar = |id: &str, name: &str, wear_ms| ListedAvatar {
        id: id.into(),
        name: name.into(),
        wear_ms,
    };
    let mut list = vec![
        avatar("avtr_1", "beta", 50),
        avatar("avtr_2", "Alpha", 0),
        avatar("avtr_3", "gamma", 900),
        avatar("avtr_4", "delta", 50),
    ];
    let order = |list: &[ListedAvatar]| list.iter().map(|a| a.name.clone()).collect::<Vec<_>>();
    sort_list(&mut list, ListSort::Name);
    assert_eq!(order(&list), ["Alpha", "beta", "delta", "gamma"]);
    sort_list(&mut list, ListSort::MostUsed);
    assert_eq!(order(&list), ["gamma", "beta", "delta", "Alpha"]);
    sort_list(&mut list, ListSort::LeastUsed);
    assert_eq!(order(&list), ["Alpha", "beta", "delta", "gamma"]);
}
