use pathfinder_geometry::vector::vec2f;

use super::*;
use crate::rendering;

#[test]
fn nested_menu_stays_above_later_clipped_fields() {
    let mut scene = Scene::new(1., rendering::Config::default());
    let menu = RectF::new(vec2f(0., 0.), vec2f(50., 50.));
    let field = RectF::new(vec2f(0., 20.), vec2f(100., 20.));
    scene.start_overlay_layer(ClipBounds::None); // Connection editor
    scene.start_overlay_layer(ClipBounds::None);
    scene.draw_rect_with_hit_recording(menu);
    let menu_z = scene.z_index();
    scene.stop_layer();

    scene.start_layer(ClipBounds::BoundedBy(field));
    scene.draw_rect_with_hit_recording(field);
    let field_z = scene.z_index();
    scene.stop_layer();
    let form_z = scene.max_active_z_index();
    scene.stop_layer();

    let painted: Vec<_> = scene
        .layers()
        .flat_map(|l| &l.rects)
        .map(|r| r.bounds)
        .collect();
    assert_eq!(painted, [field, menu]);
    assert!(!scene.is_covered(Point::new(10., 30., menu_z)));
    assert!(scene.is_covered(Point::new(10., 30., field_z)));
    assert!(scene.is_covered(Point::new(10., 30., form_z)));
    assert!(!scene.is_covered(Point::new(75., 30., field_z)));
}

#[test]
fn later_overlays_cover_nested_menus_unless_click_through() {
    let mut scene = Scene::new(1., rendering::Config::default());
    let bounds = RectF::new(vec2f(0., 0.), vec2f(50., 50.));
    scene.start_overlay_layer(ClipBounds::None);
    scene.start_overlay_layer(ClipBounds::None);
    let menu = Point::new(25., 25., scene.z_index());
    scene.draw_rect_with_hit_recording(bounds);
    scene.stop_layer();
    scene.stop_layer();

    scene.start_overlay_layer(ClipBounds::None);
    scene.set_active_layer_click_through();
    scene.draw_rect_with_hit_recording(bounds);
    scene.stop_layer();
    assert!(!scene.is_covered(menu));

    scene.start_overlay_layer(ClipBounds::None);
    scene.draw_rect_with_hit_recording(bounds);
    scene.stop_layer();
    assert!(scene.is_covered(menu));
}

#[test]
fn test_hit_rect_recording() {
    let mut scene = Scene::new(1., rendering::Config::default());
    assert_eq!(ZIndex::new(0), scene.z_index());

    scene.draw_rect_with_hit_recording(RectF::new(vec2f(0., 0.), vec2f(100., 100.)));
    assert_eq!(ZIndex::new(0), scene.z_index());
    assert!(!scene.is_covered(Point::new(10., 10., ZIndex::new(0))));

    scene.start_layer(ClipBounds::ActiveLayer);
    scene.draw_rect_with_hit_recording(RectF::new(vec2f(50., 50.), vec2f(100., 100.)));
    assert_eq!(ZIndex::new(1), scene.z_index());
    assert!(!scene.is_covered(Point::new(10., 10., ZIndex::new(0))));
    assert!(scene.is_covered(Point::new(60., 60., ZIndex::new(0))));

    scene.start_layer(ClipBounds::ActiveLayer);
    scene.draw_rect_with_hit_recording(RectF::new(vec2f(0., 0.), vec2f(100., 100.)));
    assert_eq!(ZIndex::new(2), scene.z_index());
    assert!(scene.is_covered(Point::new(10., 10., ZIndex::new(0))));
    assert!(scene.is_covered(Point::new(60., 60., ZIndex::new(1))));
}

#[test]
fn test_nested_clip_bounds_with_intersection() {
    let mut scene = Scene::new(1., rendering::Config::default());

    let bounds1 = RectF::new(Vector2F::zero(), Vector2F::new(10., 10.));
    scene.start_layer(ClipBounds::BoundedBy(bounds1));

    let bounds2 = RectF::new(Vector2F::new(5., 5.), Vector2F::new(10., 10.));
    scene.start_layer(ClipBounds::BoundedByActiveLayerAnd(bounds2));

    assert_eq!(
        scene.active_layer().clip_bounds,
        Some(RectF::new(Vector2F::new(5., 5.), Vector2F::new(5., 5.)))
    );
}

#[test]
fn test_nested_clip_bounds_with_no_intersection() {
    let mut scene = Scene::new(1., rendering::Config::default());

    let bounds1 = RectF::new(Vector2F::zero(), Vector2F::new(10., 10.));
    scene.start_layer(ClipBounds::BoundedBy(bounds1));

    let bounds2 = RectF::new(Vector2F::new(100., 100.), Vector2F::new(10., 10.));
    scene.start_layer(ClipBounds::BoundedByActiveLayerAnd(bounds2));

    // We should have explicit bounds for this layer.  (None represents a lack
    // of clipping, not clipping they layer down to nothingness.)
    assert!(scene.active_layer().clip_bounds.is_some());
    // The clip bounds should have an area of zero.
    assert!(scene.active_layer().clip_bounds.unwrap().is_empty());
}

#[test]
fn test_click_through_layer_does_not_cover_lower_layers() {
    let mut scene = Scene::new(1., rendering::Config::default());

    scene.start_layer(ClipBounds::ActiveLayer);
    scene.set_active_layer_click_through();
    scene.draw_rect_with_hit_recording(RectF::new(vec2f(0., 0.), vec2f(100., 100.)));

    assert!(!scene.is_covered(Point::new(10., 10., ZIndex::new(0))));
}
