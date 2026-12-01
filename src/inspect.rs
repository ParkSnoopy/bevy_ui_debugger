//! Hit testing over the UI stack and identity extraction for a single node.

use std::fmt::Write as _;

use bevy::{
    asset::{AssetServer, Handle},
    camera::visibility::InheritedVisibility,
    ecs::{
        component::{Component, Components},
        entity::Entity,
        hierarchy::{ChildOf, Children},
        query::{With, Without},
        system::Query,
        world::EntityRef,
    },
    image::Image,
    math::{Rect, Vec2},
    prelude::*,
    reflect::TypeRegistry,
    ui::{
        BackgroundColor,
        CalculatedClip,
        ComputedNode,
        GlobalZIndex,
        Node,
        UiGlobalTransform,
        UiStack,
        ZIndex,
        widget::ImageNode,
    },
    window::{PrimaryWindow, Window},
};

/// Marker for nodes that belong to the debugger overlay itself. Hit testing over game UI
/// skips them.
#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OverlayNode;

/// Skip this node when picking an annotation target, without changing gameplay picking.
/// Descendants remain eligible unless they also carry this marker.
#[derive(Component, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IgnoreUiDebugPick;

/// Game UI nodes that can be inspected, in the shape hit testing needs.
pub(crate) type GameNodes<'w, 's> = Query<
    'w,
    's,
    (
        Entity,
        &'static ComputedNode,
        &'static UiGlobalTransform,
        // UI nodes never get `ViewVisibility`; Bevy's own UI picking uses this one.
        Option<&'static InheritedVisibility>,
        Option<&'static CalculatedClip>,
    ),
    (With<Node>, Without<OverlayNode>, Without<IgnoreUiDebugPick>),
>;

/// Identity of a UI node at the moment it was annotated.
///
/// `rect` is in logical pixels with a top-left origin, matching `Window::cursor_position`.
#[derive(Clone, Debug, PartialEq)]
pub struct UiTarget {
    /// Entity that was annotated.
    pub entity: Entity,
    /// `index v generation` form of the entity, unique for one run of the game.
    pub id: String,
    /// `Name` component, when present.
    pub name: Option<String>,
    /// Type paths of the components that are not engine-internal, e.g. `my_game::ui::Card`.
    pub markers: Vec<String>,
    /// Own and descendant text, joined with `" / "`.
    pub text: Option<String>,
    /// Asset paths (or asset IDs) of own and descendant `ImageNode`s, with optional atlas index.
    pub images: Vec<String>,
    /// Own non-transparent `BackgroundColor` as `#rrggbbaa`, when present.
    pub background: Option<String>,
    /// 0-based sibling index inside the parent's `Children`, when parented.
    pub child_index: Option<usize>,
    /// Axis-aligned bounding box on screen, logical pixels.
    pub rect: Rect,
    /// `GlobalZIndex` or `ZIndex` of the node, when present.
    pub z_index: Option<i32>,
    /// Labels from the root to the parent of the node.
    pub ancestry: Vec<String>,
    /// Compact dump of the `Node` style.
    pub style: String,
}

impl UiTarget {
    /// One-line identity, used for the hover tooltip.
    pub fn summary(&self) -> String {
        let mut out = format!("#{}", self.id);
        if let Some(name) = &self.name {
            let _ = write!(out, " {name:?}");
        }
        if let Some(marker) = self.markers.first() {
            out.push(' ');
            out.push_str(short_path(marker));
        }
        if let Some(idx) = self.child_index {
            let _ = write!(out, "[{idx}]");
        }
        if let Some(text) = &self.text {
            let _ = write!(out, " {text:?}");
        }
        if let Some(image) = self.images.first() {
            let _ = write!(out, " img:{}", short_asset(image));
            if self.images.len() > 1 {
                let _ = write!(out, "+{}", self.images.len() - 1);
            }
        } else if self.text.is_none()
            && let Some(bg) = &self.background
        {
            let _ = write!(out, " bg:{bg}");
        }
        let _ = write!(
            out,
            " {:.0}x{:.0} @ ({:.0},{:.0})",
            self.rect.width(),
            self.rect.height(),
            self.rect.min.x,
            self.rect.min.y
        );
        out
    }

    /// Multi-line identity, used as the editor header.
    pub fn detail(&self) -> String {
        let mut lines = vec![format!(
            "#{} {}{}",
            self.id,
            self.name.as_deref().unwrap_or("(unnamed)"),
            self.child_index
                .map_or_else(String::new, |idx| format!(" [{idx}]"))
        )];
        if !self.markers.is_empty() {
            lines.push(self.markers.join(", "));
        }
        if let Some(text) = &self.text {
            lines.push(format!("text: {text}"));
        }
        if !self.images.is_empty() {
            lines.push(format!("images: {}", self.images.join(", ")));
        }
        if let Some(bg) = &self.background {
            lines.push(format!("bg: {bg}"));
        }
        lines.push(format!(
            "rect: {:.0}x{:.0} @ ({:.0},{:.0})  z: {}",
            self.rect.width(),
            self.rect.height(),
            self.rect.min.x,
            self.rect.min.y,
            self.z_index.map_or("-".to_string(), |z| z.to_string())
        ));
        if !self.ancestry.is_empty() {
            lines.push(format!("path: {}", self.ancestry.join(" > ")));
        }
        lines.join("\n")
    }
}

/// Axis-aligned logical rect of a laid-out node.
pub(crate) fn node_rect(node: &ComputedNode, transform: &UiGlobalTransform, scale: f32) -> Rect {
    Rect::from_center_half_size(transform.translation / scale, node.size / (2.0 * scale))
}

/// Topmost visible game node under the logical cursor position, innermost stack order first.
pub(crate) fn topmost_node_at(
    stack: &UiStack,
    nodes: &GameNodes,
    cursor: Vec2,
    scale: f32,
) -> Option<(Entity, Rect)> {
    let point = cursor * scale;
    stack.uinodes.iter().rev().find_map(|entity| {
        let Ok((entity, node, transform, visibility, clip)) = nodes.get(*entity) else {
            return None;
        };
        if visibility.is_some_and(|v| !v.get()) {
            return None;
        }
        if !node.contains_point(*transform, point) {
            return None;
        }
        if clip.is_some_and(|c| !c.contains_point(point)) {
            return None;
        }
        Some((entity, node_rect(node, transform, scale)))
    })
}

/// Builds the identity of a node. Returns `None` when the entity has no laid-out UI node.
pub(crate) fn describe(world: &World, entity: Entity, scale: f32) -> Option<UiTarget> {
    let entity_ref = world.get_entity(entity).ok()?;
    let node = entity_ref.get::<Node>()?;
    let computed = entity_ref.get::<ComputedNode>()?;
    let transform = entity_ref.get::<UiGlobalTransform>()?;
    let registry = world.resource::<AppTypeRegistry>().read();
    let components = world.components();

    Some(UiTarget {
        entity,
        id: format!("{}v{}", entity.index_u32(), entity.generation().to_bits()),
        name: entity_ref.get::<Name>().map(|n| n.as_str().to_string()),
        markers: markers_of(entity_ref, components, &registry),
        text: collect_text(world, entity),
        images: collect_images(world, entity),
        background: background_hex(entity_ref),
        child_index: sibling_index(world, entity),
        rect: node_rect(computed, transform, scale),
        z_index: entity_ref
            .get::<GlobalZIndex>()
            .map(|z| z.0)
            .or_else(|| entity_ref.get::<ZIndex>().map(|z| z.0)),
        ancestry: ancestry(world, entity),
        style: style_summary(node),
    })
}

fn markers_of(entity: EntityRef, components: &Components, registry: &TypeRegistry) -> Vec<String> {
    let mut markers = Vec::new();
    for id in entity.archetype().components() {
        let Some(info) = components.get_info(*id) else {
            continue;
        };
        let path = info
            .type_id()
            .and_then(|type_id| registry.get(type_id))
            .map_or_else(
                || info.name().to_string(),
                |registration| registration.type_info().type_path().to_string(),
            );
        // Without bevy's `debug` feature unreflected names are an angle-bracket placeholder.
        if path.starts_with('<') || is_engine_path(&path) {
            continue;
        }
        markers.push(path);
    }
    markers
}

fn is_engine_path(path: &str) -> bool {
    path.strip_prefix("bevy")
        .is_some_and(|rest| rest.starts_with("::") || rest.starts_with('_'))
}

fn short_path(path: &str) -> &str {
    path.rsplit("::").next().unwrap_or(path)
}

fn short_asset(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn collect_images(world: &World, entity: Entity) -> Vec<String> {
    let asset_server = world.get_resource::<AssetServer>();
    let default_handle = Handle::<Image>::default();
    let mut images = Vec::new();
    let mut queue = std::collections::VecDeque::from([(entity, 0usize)]);
    while let Some((current, depth)) = queue.pop_front() {
        let Ok(entity_ref) = world.get_entity(current) else {
            continue;
        };
        if let Some(image_node) = entity_ref.get::<ImageNode>()
            && image_node.image != default_handle
        {
            let mut label = asset_server
                .and_then(|server| server.get_path(&image_node.image))
                .map(|path| path.to_string())
                .or_else(|| image_node.image.path().map(ToString::to_string))
                .unwrap_or_else(|| format!("Image#{:?}", image_node.image.id()));
            if let Some(atlas) = &image_node.texture_atlas {
                let _ = write!(label, "[{}]", atlas.index);
            }
            if !images.contains(&label) {
                images.push(label);
            }
        }
        if depth < 3
            && let Some(children) = entity_ref.get::<Children>()
        {
            queue.extend(children.iter().map(|child| (child, depth + 1)));
        }
        if images.len() >= 8 {
            break;
        }
    }
    images
}

fn background_hex(entity: EntityRef) -> Option<String> {
    let color = entity.get::<BackgroundColor>()?.0.to_srgba();
    if color.alpha <= 0.0 {
        return None;
    }
    let [r, g, b, a] = color.to_u8_array();
    Some(format!("#{r:02x}{g:02x}{b:02x}{a:02x}"))
}

fn sibling_index(world: &World, entity: Entity) -> Option<usize> {
    let parent = world.get_entity(entity).ok()?.get::<ChildOf>()?.parent();
    let children = world.get_entity(parent).ok()?.get::<Children>()?;
    children.iter().position(|child| child == entity)
}

fn collect_text(world: &World, entity: Entity) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut queue = std::collections::VecDeque::from([(entity, 0usize)]);
    while let Some((current, depth)) = queue.pop_front() {
        let Ok(entity_ref) = world.get_entity(current) else {
            continue;
        };
        let own = entity_ref
            .get::<Text>()
            .map(|text| text.0.as_str())
            .or_else(|| entity_ref.get::<TextSpan>().map(|span| span.0.as_str()));
        if let Some(text) = own.map(str::trim).filter(|text| !text.is_empty()) {
            parts.push(text.to_string());
        }
        if depth < 3
            && let Some(children) = entity_ref.get::<Children>()
        {
            queue.extend(children.iter().map(|child| (child, depth + 1)));
        }
        if parts.len() >= 10 {
            break;
        }
    }
    (!parts.is_empty()).then(|| truncate(&parts.join(" / "), 120))
}

fn ancestry(world: &World, entity: Entity) -> Vec<String> {
    let mut path = Vec::new();
    let components = world.components();
    let registry = world.resource::<AppTypeRegistry>().read();
    let mut current = world
        .get_entity(entity)
        .ok()
        .and_then(|e| e.get::<ChildOf>())
        .map(ChildOf::parent);
    while let Some(parent) = current {
        let Ok(entity_ref) = world.get_entity(parent) else {
            break;
        };
        path.push(node_label(entity_ref, components, &registry));
        current = entity_ref.get::<ChildOf>().map(ChildOf::parent);
        if path.len() >= 12 {
            break;
        }
    }
    path.reverse();
    path
}

fn node_label(entity: EntityRef, components: &Components, registry: &TypeRegistry) -> String {
    if let Some(name) = entity.get::<Name>() {
        return name.as_str().to_string();
    }
    markers_of(entity, components, registry)
        .first()
        .map_or_else(
            || format!("Node#{}", entity.id().index_u32()),
            |marker| short_path(marker).to_string(),
        )
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn style_summary(node: &Node) -> String {
    let rect = |r: &UiRect| format!("{:?} {:?} {:?} {:?}", r.left, r.top, r.right, r.bottom);
    format!(
        "display={:?} position={:?} size=({:?}, {:?}) min=({:?}, {:?}) max=({:?}, {:?}) \
         padding=[{}] margin=[{}] border=[{}] flex={:?} wrap={:?} grow={} basis={:?} \
         justify={:?} align={:?} gap=({:?}, {:?}) overflow={:?} inset=[{:?} {:?} {:?} {:?}]",
        node.display,
        node.position_type,
        node.width,
        node.height,
        node.min_width,
        node.min_height,
        node.max_width,
        node.max_height,
        rect(&node.padding),
        rect(&node.margin),
        rect(&node.border),
        node.flex_direction,
        node.flex_wrap,
        node.flex_grow,
        node.flex_basis,
        node.justify_content,
        node.align_items,
        node.row_gap,
        node.column_gap,
        node.overflow,
        node.left,
        node.top,
        node.right,
        node.bottom,
    )
}

/// Logical size of the primary window, or `None` when there is no primary window.
pub(crate) fn primary_window_size(world: &mut World) -> Option<Vec2> {
    let window = world
        .query_filtered::<&Window, With<PrimaryWindow>>()
        .single(world)
        .ok()?;
    Some(Vec2::new(window.width(), window.height()))
}

/// Scale factor of the primary window, or `1.0` when there is no primary window.
pub(crate) fn primary_window_scale(world: &mut World) -> f32 {
    world
        .query_filtered::<&Window, With<PrimaryWindow>>()
        .single(world)
        .map_or(1.0, Window::scale_factor)
}

#[cfg(test)]
mod tests {
    use bevy::ecs::system::SystemState;

    use super::*;

    #[test]
    fn annotation_can_pick_through_an_explicitly_excluded_node() {
        let mut world = World::new();
        let mut spawn_node = || {
            let mut computed = ComputedNode::default();
            computed.size = Vec2::splat(100.0);
            world
                .spawn((Node::default(), computed, InheritedVisibility::VISIBLE))
                .id()
        };
        let target = spawn_node();
        let overlay = spawn_node();
        let stack = UiStack {
            uinodes: vec![target, overlay],
            ..default()
        };
        let mut nodes = SystemState::<GameNodes>::new(&mut world);
        let hit = |nodes: GameNodes| {
            topmost_node_at(&stack, &nodes, Vec2::ZERO, 1.0).map(|(entity, _)| entity)
        };
        assert_eq!(nodes.get(&world).ok().and_then(hit), Some(overlay));
        world.entity_mut(overlay).insert(IgnoreUiDebugPick);
        assert_eq!(nodes.get(&world).ok().and_then(hit), Some(target));
    }

    #[test]
    fn describe_distinguishes_non_text_image_swaps_and_sibling_indices() {
        let mut world = World::new();
        world.init_resource::<AppTypeRegistry>();

        let mut images = Assets::<Image>::default();
        let img_a = images.add(Image::default());
        let img_b = images.add(Image::default());

        let parent = world.spawn(Node::default()).id();

        let first = world
            .spawn((
                ChildOf(parent),
                Node::default(),
                ComputedNode::default(),
                UiGlobalTransform::default(),
                ImageNode::new(img_a),
            ))
            .id();
        let second = world
            .spawn((
                ChildOf(parent),
                Node::default(),
                ComputedNode::default(),
                UiGlobalTransform::default(),
                BackgroundColor(Color::srgba(0.2, 0.4, 0.6, 1.0)),
            ))
            .id();

        let before = describe(&world, first, 1.0);
        assert!(before.is_some());
        if let Some(before) = before {
            assert_eq!(before.child_index, Some(0));
            assert_eq!(before.images.len(), 1);
            world.entity_mut(first).insert(ImageNode::new(img_b));
            let after = describe(&world, first, 1.0);
            assert!(after.is_some());
            if let Some(after) = after {
                assert_ne!(before.images, after.images);
                assert_ne!(before.summary(), after.summary());
                assert_ne!(before.detail(), after.detail());
            }
        }

        let sibling = describe(&world, second, 1.0);
        assert!(sibling.is_some());
        if let Some(sibling) = sibling {
            assert_eq!(sibling.child_index, Some(1));
            assert_eq!(sibling.images, Vec::<String>::new());
            assert!(sibling.background.is_some());
        }
    }
}
