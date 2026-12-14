use hub_core::gem::{gem_layout, hit_test, initials, page_sizes, svg_path, text_on, Pt};

const W: f32 = 1000.0;
const H: f32 = 600.0;

fn area(points: &[Pt]) -> f32 {
    let twice_area: f32 = points
        .iter()
        .zip(points.iter().cycle().skip(1))
        .map(|(&(x0, y0), &(x1, y1))| x0 * y1 - x1 * y0)
        .sum();
    twice_area.abs() / 2.0
}

#[test]
fn areas_equal() {
    for n in 1..=10 {
        let tiles = gem_layout(n, W, H, 0.0);
        let expected = W * H / n as f32;
        assert_eq!(tiles.len(), n);
        for tile in &tiles {
            assert!(
                (area(&tile.points) - expected).abs() <= expected * 0.01,
                "{n}"
            );
        }
        if n >= 7 {
            let facet = &tiles[n - 1];
            assert_eq!(facet.points.len(), 4);
            assert_eq!(facet.label_at, (W / 2.0, H / 2.0));
        }
    }
}

#[test]
fn covers_rect() {
    for n in 1..=10 {
        let total: f32 = gem_layout(n, W, H, 0.0)
            .iter()
            .map(|tile| area(&tile.points))
            .sum();
        assert!((total - W * H).abs() <= W * H * 0.001, "{n}");
    }
}

#[test]
fn hit_exact() {
    let tiles = gem_layout(2, W, H, 0.0);
    assert_eq!(hit_test(&tiles, 990.0, 10.0), Some(0));
    assert_eq!(hit_test(&tiles, 10.0, 590.0), Some(1));
    assert_eq!(hit_test(&tiles, -1.0, -1.0), None);
    let inset = gem_layout(2, W, H, 5.0);
    assert_eq!(hit_test(&inset, W / 2.0, H / 2.0), None);

    for n in 1..=10 {
        for gap in [0.0, 5.0] {
            let tiles = gem_layout(n, W, H, gap);
            for (i, tile) in tiles.iter().enumerate() {
                let (x, y) = tile.label_at;
                assert_eq!(hit_test(&tiles, x, y), Some(i), "{n} tiles, gap {gap}");
            }
        }
    }
}

#[test]
fn two_is_split() {
    let tiles = gem_layout(2, W, H, 0.0);
    assert_eq!(tiles.len(), 2);
    for tile in &tiles {
        assert_eq!(tile.points.len(), 3);
        assert!(tile.points.contains(&(0.0, 0.0)));
        assert!(tile.points.contains(&(W, H)));
    }
    assert!(tiles[0].points.contains(&(W, 0.0)));
    assert!(tiles[1].points.contains(&(0.0, H)));
    assert_eq!(
        svg_path(&[(0.0, 0.0), (W, 0.0), (W, H)]),
        "M 0 0 L 1000 0 L 1000 600 Z"
    );
}

#[test]
fn contrast() {
    assert_eq!(text_on("#f4eefa"), "#000000");
    assert_eq!(text_on("#34344a"), "#ffffff");
    assert_eq!(text_on("#777777"), "#000000");
    assert_eq!(text_on("#757575"), "#ffffff");
}

#[test]
fn initials_examples() {
    assert_eq!(initials("TS-OC-3.5.4"), "3.5");
    assert_eq!(initials("TS-OC-3.6.5"), "3.6");
    assert_eq!(initials("TS-OC-3.6.4-Clone"), "3.6 C");
    assert_eq!(initials("TS-OC-3.6.5-Rec"), "3.6 R");
    assert_eq!(initials("TS-OC-3.6.5-Protected"), "3.6 P");
    assert_eq!(initials("TS-OC-3.5.4-Light"), "3.5 L");
    assert_eq!(initials("Light Lime Sample FT"), "LLS");
    assert_eq!(initials("TS-OC-3\u{2024}5\u{2024}4"), "3.5");
    assert_eq!(initials("TS-OC-XY-FaceTest"), "XY");
    assert_eq!(initials("TS-OC-Sample"), "Sam");
    assert_eq!(initials("TS-Robot1-Recording"), "Rob");
}

#[test]
fn paging() {
    assert_eq!(page_sizes(21, 10), [7, 7, 7]);
    assert_eq!(page_sizes(5, 10), [5]);
    assert!(page_sizes(0, 10).is_empty());
    assert_eq!(page_sizes(22, 10), [8, 7, 7]);
}
