//! The overlay: pencil toggle, hover highlight, tooltip, note editor and pins.

use std::path::PathBuf;

use bevy::{
    app::{App, Plugin, PreUpdate, Startup, Update},
    asset::Handle,
    color::Color,
    ecs::{
        entity::Entity,
        hierarchy::ChildOf,
        message::MessageReader,
        query::With,
        system::{Commands, Query, Res, ResMut},
        world::World,
    },
    input::{
        ButtonInput,
        ButtonState,
        InputSystems,
        keyboard::{Key, KeyCode, KeyboardInput, keyboard_input_system},
        mouse::{MouseButton, MouseButtonInput, mouse_button_input_system},
    },
    input_focus::{
        FocusCause,
        FocusedInput,
        InputFocus,
        InputFocusSystems,
        tab_navigation::TabIndex,
    },
    picking::Pickable,
    prelude::*,
    text::{
        EditableText,
        EditableTextSystems,
        Font,
        FontSize,
        FontSource,
        TextColor,
        TextCursorStyle,
        TextEdit,
        TextFont,
        TextLayout,
    },
    time::Time,
    ui::{ComputedNode, UiGlobalTransform, UiStack, widget::Text},
    ui_widgets::{TextInput, TextInputPlugin, UiWidgetsPlugins},
    window::{Ime, PrimaryWindow, Window},
};

use crate::{
    inspect::{self, GameNodes, OverlayNode, UiTarget},
    log::{Note, NoteHistory, NoteSink},
};

const ACCENT: Color = Color::srgb(1.0, 0.72, 0.2);
const PANEL_BG: Color = Color::srgb(0.09, 0.10, 0.13);
const FIELD_BG: Color = Color::srgb(0.04, 0.04, 0.06);
const MUTED: Color = Color::srgb(0.62, 0.66, 0.73);
const EDITOR_WIDTH: f32 = 560.0;
const EDITOR_HEIGHT: f32 = 240.0;
const PIN_SIZE: f32 = 30.0;
/// Font size of all overlay text, in logical pixels.
const FONT_PX: f32 = 20.0;

#[derive(Component)]
struct OverlayRoot;
#[derive(Component)]
struct AnnotationToolbar;
#[derive(Component)]
struct PencilButton;
#[derive(Component)]
struct PencilLabel;
#[derive(Component)]
struct GameNoteButton;
#[derive(Component)]
struct HighlightRect;
#[derive(Component)]
struct Tooltip;
#[derive(Component)]
struct TooltipLabel;
#[derive(Component)]
struct PinsRoot;
#[derive(Component)]
struct EditorPanel;
#[derive(Component)]
struct EditorInput;

#[derive(Component)]
struct Pin {
    target: Entity,
}

#[derive(Resource)]
struct Config {
    toggle_key: KeyCode,
    font: Option<Handle<Font>>,
    button_position: UiRect,
    verbose: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditorAction {
    Submit,
    Cancel,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Selection {
    Game,
    Node(Entity),
}

/// Requests recorded in `PreUpdate` and consumed later in the same frame.
#[derive(Default)]
struct Pending {
    /// The toggle key was pressed.
    toggle: bool,
    /// This frame's input was meant for the overlay even though inspect mode is off.
    swallow: bool,
}

#[derive(Resource, Default)]
struct OverlayState {
    root: Option<Entity>,
    pencil: Option<Entity>,
    game_note: Option<Entity>,
    highlight: Option<Entity>,
    tooltip: Option<Entity>,
    pins_root: Option<Entity>,
    editor_panel: Option<Entity>,
    editor_input: Option<Entity>,
    visible: bool,
    inspecting: bool,
    hovered: Option<(Entity, Rect)>,
    described_hover: Option<Entity>,
    hover_target: Option<UiTarget>,
    selected: Option<Selection>,
    selected_at: Option<Vec2>,
    described_selected: Option<Selection>,
    target: Option<UiTarget>,
    click: Option<Vec2>,
    pending: Pending,
    editor_action: Option<EditorAction>,
    seq: u32,
    pending_pin: Option<(Entity, u32)>,
    /// Keys the input method passed through right after committing a syllable. Bevy drops them
    /// because the editor still reports a composition, so they are replayed once it is applied.
    deferred_keys: Vec<(Entity, KeyboardInput)>,
}

/// True for frames in which the debugger owns the game's keyboard and mouse input.
#[derive(Resource, Default)]
pub struct UiDebuggerInput(pub bool);

/// Adds the annotation overlay to the app.
///
/// Attach it only when the host's own switch says so, for example
/// `if args.ui_debug { app.add_plugins(UiDebuggerPlugin { verbose: args.verbose, ..default() }); }`.
pub struct UiDebuggerPlugin {
    /// Key that shows or hides the whole overlay.
    pub toggle_key: KeyCode,
    /// Directory that receives `ui-debug-notes.jsonl`. Notes are also printed to stderr as one
    /// block when the game ends.
    pub log_dir: Option<PathBuf>,
    /// Font used by the overlay. Without it Bevy's default font is used when available.
    pub font: Option<Handle<Font>>,
    /// Absolute offsets of the toggle button; move it where the game has no UI of its own.
    pub button_position: UiRect,
    /// Write the full detail (`seq`, `t`, `rect`, `style`, `cursor`, `window`) into each note.
    /// Off by default; the host decides how to expose it.
    pub verbose: bool,
}

impl Default for UiDebuggerPlugin {
    fn default() -> Self {
        Self {
            toggle_key: KeyCode::F10,
            log_dir: None,
            font: None,
            button_position: UiRect::new(Val::Auto, Val::Px(12.0), Val::Auto, Val::Px(12.0)),
            verbose: false,
        }
    }
}

impl Plugin for UiDebuggerPlugin {
    fn build(&self, app: &mut App) {
        if !app.is_plugin_added::<TextInputPlugin>() {
            app.add_plugins(UiWidgetsPlugins);
        }
        app.init_resource::<OverlayState>()
            .init_resource::<NoteHistory>()
            .insert_resource(Config {
                toggle_key: self.toggle_key,
                font: self.font.clone(),
                button_position: self.button_position,
                verbose: self.verbose,
            })
            .insert_resource(NoteSink::open(self.log_dir.clone()))
            .init_resource::<UiDebuggerInput>()
            .add_systems(Startup, spawn_overlay)
            .add_systems(Last, print_notes_on_exit)
            .add_systems(PreUpdate, (read_hotkey, capture_click).chain())
            .add_systems(
                PreUpdate,
                // Inside `InputSystems`, so any game system ordered after that set sees
                // the cleaned input; an unordered game system may still run first.
                suppress_game_input
                    .in_set(InputSystems)
                    .after(keyboard_input_system)
                    .after(mouse_button_input_system)
                    .after(capture_click)
                    .before(InputFocusSystems::Dispatch),
            )
            .add_systems(
                PreUpdate,
                stash_keys_after_commit
                    .after(keyboard_input_system)
                    .before(InputFocusSystems::Dispatch),
            )
            .add_systems(
                PostUpdate,
                (replay_stashed_keys, flatten_editor_newlines).after(EditableTextSystems),
            )
            .add_systems(
                Update,
                (
                    refresh_mode,
                    update_hover,
                    handle_click,
                    describe,
                    sync_editor,
                    update_pins,
                    update_tooltip,
                )
                    .chain(),
            );
    }
}

fn spawn_overlay(mut commands: Commands, config: Res<Config>, mut state: ResMut<OverlayState>) {
    let font = config.font.clone();
    let text_style = TextFont {
        font_size: FontSize::Px(FONT_PX),
        font: font_source(font.as_ref()),
        ..default()
    };
    let root = commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                left: Val::Percent(0.0),
                top: Val::Percent(0.0),
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                ..default()
            },
            GlobalZIndex(i32::MAX - 2),
            Pickable::IGNORE,
            OverlayNode,
            OverlayRoot,
        ))
        .with_children(|parent| {
            state.highlight = Some(
                parent
                    .spawn((
                        Node {
                            position_type: PositionType::Absolute,
                            ..default()
                        },
                        BackgroundColor(Color::srgba(1.0, 0.72, 0.2, 0.12)),
                        BorderColor::all(ACCENT),
                        Outline {
                            color: ACCENT,
                            width: Val::Px(1.0),
                            offset: Val::ZERO,
                        },
                        Pickable::IGNORE,
                        Visibility::Hidden,
                        OverlayNode,
                        HighlightRect,
                    ))
                    .id(),
            );
            state.pins_root = Some(
                parent
                    .spawn((
                        Node {
                            position_type: PositionType::Absolute,
                            left: Val::Percent(0.0),
                            top: Val::Percent(0.0),
                            width: Val::Percent(100.0),
                            height: Val::Percent(100.0),
                            ..default()
                        },
                        Pickable::IGNORE,
                        OverlayNode,
                        PinsRoot,
                    ))
                    .id(),
            );
            let tooltip = parent
                .spawn((
                    Node {
                        position_type: PositionType::Absolute,
                        padding: UiRect::all(Val::Px(8.0)),
                        border_radius: BorderRadius::all(Val::Px(4.0)),
                        ..default()
                    },
                    BackgroundColor(PANEL_BG),
                    BorderColor::all(MUTED),
                    Pickable::IGNORE,
                    Visibility::Hidden,
                    OverlayNode,
                    Tooltip,
                ))
                .with_child((
                    Node::default(),
                    Text::new(""),
                    text_style.clone(),
                    TextColor(Color::WHITE),
                    TextLayout::no_wrap(),
                    OverlayNode,
                    TooltipLabel,
                ))
                .id();
            state.tooltip = Some(tooltip);
            parent
                .spawn((
                    Node {
                        position_type: PositionType::Absolute,
                        left: config.button_position.left,
                        right: config.button_position.right,
                        top: config.button_position.top,
                        bottom: config.button_position.bottom,
                        flex_direction: if config.button_position.left == Val::Auto {
                            FlexDirection::RowReverse
                        } else {
                            FlexDirection::Row
                        },
                        column_gap: Val::Px(8.0),
                        ..default()
                    },
                    AnnotationToolbar,
                    Pickable::IGNORE,
                    OverlayNode,
                ))
                .with_children(|toolbar| {
                    for (pencil, title, width) in [(true, "UI", 52.0), (false, "Game", 76.0)] {
                        let mut button = toolbar.spawn((
                            Node {
                                display: if pencil { Display::Flex } else { Display::None },
                                width: Val::Px(width),
                                height: Val::Px(40.0),
                                align_items: AlignItems::Center,
                                justify_content: JustifyContent::Center,
                                border_radius: BorderRadius::all(Val::Px(6.0)),
                                ..default()
                            },
                            BackgroundColor(PANEL_BG),
                            Outline {
                                color: ACCENT,
                                width: Val::Px(2.0),
                                offset: Val::ZERO,
                            },
                            Pickable::default(),
                            GlobalZIndex(i32::MAX),
                            OverlayNode,
                        ));
                        button.with_children(|button| {
                            let mut text = button.spawn((
                                Text::new(title),
                                text_style.clone(),
                                TextColor(ACCENT),
                                TextLayout::no_wrap(),
                                Pickable::IGNORE,
                                OverlayNode,
                            ));
                            if pencil {
                                text.insert(PencilLabel);
                            }
                        });
                        if pencil {
                            state.pencil = Some(button.insert(PencilButton).id());
                        } else {
                            state.game_note = Some(button.insert(GameNoteButton).id());
                        }
                    }
                });
        })
        .id();
    state.root = Some(root);
    state.visible = true;
    bevy::log::info!(
        "bevy_ui_debugger overlay active: toggle with {:?}, click the corner button to annotate",
        config.toggle_key
    );
}

/// Prints the buffered notes as one block once the game is asked to exit.
fn print_notes_on_exit(mut exits: MessageReader<AppExit>, mut sink: ResMut<NoteSink>) {
    if exits.read().next().is_some() {
        sink.print_all();
    }
}

fn font_source(font: Option<&Handle<Font>>) -> FontSource {
    font.cloned()
        .map_or_else(FontSource::default, FontSource::Handle)
}

fn label(
    font: Option<&Handle<Font>>,
    body: &str,
    size: f32,
    color: Color,
    wrap: bool,
) -> (Text, TextFont, TextColor, TextLayout) {
    let layout = if wrap {
        TextLayout::default()
    } else {
        TextLayout::no_wrap()
    };
    (
        Text::new(body),
        TextFont {
            font_size: FontSize::Px(size),
            font: font_source(font),
            ..default()
        },
        TextColor(color),
        layout,
    )
}

fn read_hotkey(
    mut reader: MessageReader<KeyboardInput>,
    config: Res<Config>,
    mut state: ResMut<OverlayState>,
) {
    for input in reader.read() {
        if input.state != ButtonState::Pressed || input.repeat {
            continue;
        }
        if input.key_code == config.toggle_key {
            state.pending.toggle = true;
            state.pending.swallow = true;
        } else if input.logical_key == Key::Escape
            && state.visible
            && state.inspecting
            && state.editor_panel.is_none()
        {
            state.inspecting = false;
            state.selected = None;
            state.pending.swallow = true;
        }
    }
}

fn capture_click(
    mut reader: MessageReader<MouseButtonInput>,
    windows: Query<(Entity, &Window), With<PrimaryWindow>>,
    buttons: Query<(&ComputedNode, &UiGlobalTransform), With<PencilButton>>,
    mut state: ResMut<OverlayState>,
) {
    let Ok((primary, window)) = windows.single() else {
        return;
    };
    for input in reader.read() {
        if input.window != primary
            || input.button != MouseButton::Left
            || input.state != ButtonState::Pressed
        {
            continue;
        }
        let Some(position) = window.cursor_position() else {
            continue;
        };
        state.click = Some(position);
        // The toggle button sits over the game, so its click must not reach the game either.
        let point = position * window.scale_factor();
        if state.visible
            && buttons
                .iter()
                .any(|(node, transform)| node.contains_point(*transform, point))
        {
            state.pending.swallow = true;
        }
    }
}

/// While inspecting, the game must not react to the keys and buttons used for annotation.
fn suppress_game_input(
    mut keys_code: ResMut<ButtonInput<KeyCode>>,
    mut keys: ResMut<ButtonInput<Key>>,
    mut mouse: ResMut<ButtonInput<MouseButton>>,
    focus: Res<InputFocus>,
    mut capture: ResMut<UiDebuggerInput>,
    mut state: ResMut<OverlayState>,
) {
    let swallow = std::mem::take(&mut state.pending.swallow);
    let editor_focused = state
        .editor_input
        .is_some_and(|editor| focus.get() == Some(editor));
    capture.0 = state.inspecting || editor_focused || swallow;
    if !capture.0 {
        return;
    }
    let held_codes: Vec<KeyCode> = keys_code
        .get_pressed()
        .copied()
        .filter(|code| is_modifier_code(*code))
        .collect();
    let held_keys: Vec<Key> = keys
        .get_pressed()
        .filter(|key| is_modifier_key(key))
        .cloned()
        .collect();
    keys_code.reset_all();
    for code in held_codes {
        keys_code.press(code);
    }
    keys.reset_all();
    for key in held_keys {
        keys.press(key);
    }
    mouse.reset_all();
}

#[cfg(test)]
#[test]
fn focused_note_editor_blocks_held_game_keys_until_focus_leaves() {
    let mut app = App::new();
    let editor = app.world_mut().spawn_empty().id();
    let mut focus = InputFocus::default();
    focus.set(editor, FocusCause::Auto);
    let mut keys = ButtonInput::default();
    keys.press(KeyCode::KeyW);
    keys.press(KeyCode::ShiftLeft);
    app.insert_resource(focus)
        .insert_resource(keys)
        .init_resource::<ButtonInput<Key>>()
        .init_resource::<ButtonInput<MouseButton>>()
        .init_resource::<UiDebuggerInput>()
        .insert_resource(OverlayState {
            editor_input: Some(editor),
            ..Default::default()
        })
        .add_systems(PreUpdate, suppress_game_input);

    app.update();
    let keys = app.world().resource::<ButtonInput<KeyCode>>();
    assert!(!keys.pressed(KeyCode::KeyW));
    assert!(keys.pressed(KeyCode::ShiftLeft));
    assert!(app.world().resource::<UiDebuggerInput>().0);

    app.world_mut().resource_mut::<InputFocus>().clear();
    app.update();
    assert!(!app.world().resource::<UiDebuggerInput>().0);
}

fn is_modifier_code(code: KeyCode) -> bool {
    matches!(
        code,
        KeyCode::ControlLeft
            | KeyCode::ControlRight
            | KeyCode::AltLeft
            | KeyCode::AltRight
            | KeyCode::ShiftLeft
            | KeyCode::ShiftRight
            | KeyCode::SuperLeft
            | KeyCode::SuperRight
    )
}

fn is_modifier_key(key: &Key) -> bool {
    matches!(
        key,
        Key::Control | Key::Alt | Key::Shift | Key::Super | Key::Meta | Key::Hyper
    )
}

fn refresh_mode(
    mut state: ResMut<OverlayState>,
    mut roots: Query<(&mut Visibility, &mut Pickable), With<OverlayRoot>>,
    mut pencil: Query<&mut BackgroundColor, With<PencilButton>>,
    mut pencil_label: Query<&mut TextColor, With<PencilLabel>>,
    mut game_note: Query<&mut Node, With<GameNoteButton>>,
) {
    if state.pending.toggle {
        state.pending.toggle = false;
        state.visible = !state.visible;
        if !state.visible {
            state.inspecting = false;
            state.selected = None;
        }
    }
    let visible = state.visible;
    let inspecting = state.inspecting;
    for (mut visibility, mut pickable) in &mut roots {
        *visibility = if visible {
            Visibility::Visible
        } else {
            Visibility::Hidden
        };
        *pickable = if inspecting {
            Pickable {
                should_block_lower: true,
                is_hoverable: true,
            }
        } else {
            Pickable::IGNORE
        };
    }
    for mut background in &mut pencil {
        background.0 = if inspecting { ACCENT } else { PANEL_BG };
    }
    for mut color in &mut pencil_label {
        color.0 = if inspecting { Color::BLACK } else { ACCENT };
    }
    for mut button in &mut game_note {
        button.display = if inspecting {
            Display::Flex
        } else {
            Display::None
        };
    }
}

fn update_hover(
    mut state: ResMut<OverlayState>,
    stack: Res<UiStack>,
    windows: Query<&Window, With<PrimaryWindow>>,
    game_nodes: GameNodes,
    toolbar: Query<(&ComputedNode, &UiGlobalTransform), With<AnnotationToolbar>>,
    mut highlight: Query<(&mut Node, &mut Visibility), With<HighlightRect>>,
) {
    let hovered = if state.visible && state.inspecting && state.editor_panel.is_none() {
        windows
            .single()
            .ok()
            .and_then(|window| window.cursor_position().zip(Some(window.scale_factor())))
            .and_then(|(cursor, scale)| {
                if toolbar
                    .single()
                    .is_ok_and(|(node, transform)| node.contains_point(*transform, cursor * scale))
                {
                    None
                } else {
                    inspect::topmost_node_at(&stack, &game_nodes, cursor, scale)
                }
            })
    } else {
        None
    };
    if let Ok((mut node, mut visibility)) = highlight.single_mut() {
        match hovered {
            Some((_, rect)) => {
                node.left = Val::Px(rect.min.x);
                node.top = Val::Px(rect.min.y);
                node.width = Val::Px(rect.width());
                node.height = Val::Px(rect.height());
                *visibility = Visibility::Visible;
            }
            None => *visibility = Visibility::Hidden,
        }
    }
    state.hovered = hovered;
}

fn handle_click(
    mut state: ResMut<OverlayState>,
    stack: Res<UiStack>,
    windows: Query<&Window, With<PrimaryWindow>>,
    game_nodes: GameNodes,
    overlay_nodes: Query<(Entity, &ComputedNode, &UiGlobalTransform), With<OverlayNode>>,
    parents: Query<&ChildOf>,
) {
    let Some(cursor) = state.click.take() else {
        return;
    };
    if !state.visible {
        return;
    }
    let Ok(window) = windows.single() else {
        return;
    };
    let scale = window.scale_factor();
    let point = cursor * scale;
    let overlay_hit = stack.uinodes.iter().rev().copied().find(|entity| {
        overlay_nodes
            .get(*entity)
            .is_ok_and(|(_, node, transform)| node.contains_point(*transform, point))
    });
    if let Some(pencil) = state.pencil
        && overlay_hit.is_some_and(|hit| in_subtree(hit, pencil, &parents))
    {
        state.inspecting = !state.inspecting;
        state.selected = None;
        return;
    }
    if !state.inspecting || state.editor_panel.is_some() {
        return;
    }
    state.selected = if let Some(game_note) = state.game_note
        && overlay_hit.is_some_and(|hit| in_subtree(hit, game_note, &parents))
    {
        Some(Selection::Game)
    } else {
        inspect::topmost_node_at(&stack, &game_nodes, cursor, scale)
            .map(|(entity, _)| Selection::Node(entity))
    };
    state.selected_at = state.selected.map(|_| cursor);
}

fn in_subtree(entity: Entity, root: Entity, parents: &Query<&ChildOf>) -> bool {
    let mut current = Some(entity);
    for _ in 0..32 {
        match current {
            Some(candidate) if candidate == root => return true,
            Some(candidate) => {
                current = parents.get(candidate).ok().map(ChildOf::parent);
            }
            None => return false,
        }
    }
    false
}

/// Exclusive step: builds identities for the hovered and selected nodes and applies the
/// editor decision. Re-describes the hovered node while inspecting so in-place swaps of
/// non-text content (such as standing portraits or item icons on the same entity) stay current.
fn describe(world: &mut World) {
    let scale = inspect::primary_window_scale(world);
    let (inspecting, hover, selected, selected_changed, action) = {
        let state = world.resource::<OverlayState>();
        let hover = state.hovered.map(|(entity, _)| entity);
        (
            state.visible && state.inspecting,
            hover,
            state.selected,
            state.selected != state.described_selected,
            state.editor_action,
        )
    };
    let hover_target = (inspecting && selected.is_none())
        .then(|| hover.and_then(|entity| inspect::describe(world, entity, scale)))
        .flatten();
    let target = match selected {
        Some(Selection::Node(entity)) if selected_changed => {
            inspect::describe(world, entity, scale)
        }
        _ => None,
    };
    {
        let mut state = world.resource_mut::<OverlayState>();
        state.described_hover = hover;
        if inspecting && selected.is_none() {
            state.hover_target = hover_target;
        } else if hover.is_none() {
            state.hover_target = None;
        }
        if selected_changed {
            state.described_selected = selected;
            state.target = target;
        }
    }
    if let Some(action) = action {
        world.resource_mut::<OverlayState>().editor_action = None;
        apply_editor_action(world, action);
    }
}

fn apply_editor_action(world: &mut World, action: EditorAction) {
    let Some(input) = world.resource::<OverlayState>().editor_input else {
        return;
    };
    if action == EditorAction::Cancel {
        let mut state = world.resource_mut::<OverlayState>();
        state.selected = None;
        state.described_selected = None;
        state.target = None;
        return;
    }
    let text = world
        .get_entity(input)
        .ok()
        .and_then(|entity| entity.get::<EditableText>())
        .map_or_else(String::new, |editable| {
            editable.value().to_string().trim().to_string()
        });
    let state = world.resource::<OverlayState>();
    let target = match state.selected {
        Some(Selection::Game) => None,
        Some(Selection::Node(_)) => {
            let Some(target) = state.target.clone() else {
                return;
            };
            Some(target)
        }
        None => return,
    };
    let Some(cursor) = state.selected_at else {
        return;
    };
    {
        let mut state = world.resource_mut::<OverlayState>();
        state.selected = None;
        state.described_selected = None;
        state.target = None;
    }
    if text.is_empty() {
        return;
    }
    let time_secs = world.resource::<Time>().elapsed_secs_f64();
    let window = inspect::primary_window_size(world).unwrap_or(Vec2::ZERO);
    let note = {
        let mut state = world.resource_mut::<OverlayState>();
        state.seq += 1;
        Note {
            seq: state.seq,
            time_secs,
            cursor,
            window,
            target,
            text,
        }
    };
    let verbose = world.resource::<Config>().verbose;
    world
        .resource_mut::<NoteSink>()
        .write(&note.to_line(verbose));
    if let Some(target) = &note.target {
        world.resource_mut::<OverlayState>().pending_pin = Some((target.entity, note.seq));
    }
    world.resource_mut::<NoteHistory>().notes.push(note);
}

fn sync_editor(
    mut commands: Commands,
    mut state: ResMut<OverlayState>,
    config: Res<Config>,
    mut focus: ResMut<InputFocus>,
    windows: Query<&Window, With<PrimaryWindow>>,
) {
    let selection = state.selected.filter(|_| state.visible && state.inspecting);
    if let Some(selection) = selection {
        if state.editor_panel.is_some() {
            return;
        }

        let window = windows.single().map_or(Vec2::new(1280.0, 720.0), |window| {
            Vec2::new(window.width(), window.height())
        });
        let (title, (x, y)) = match selection {
            Selection::Game => {
                (
                    "Game".to_owned(),
                    (
                        ((window.x - EDITOR_WIDTH) / 2.0).max(8.0),
                        ((window.y - EDITOR_HEIGHT) / 2.0).max(8.0),
                    ),
                )
            }
            Selection::Node(_) => {
                let Some(target) = &state.target else {
                    return;
                };
                (target.detail(), editor_placement(target.rect, window))
            }
        };
        let font = config.font.clone();
        let mut input_entity = Entity::PLACEHOLDER;
        let panel = commands
            .spawn((
                Node {
                    position_type: PositionType::Absolute,
                    left: Val::Px(x),
                    top: Val::Px(y),
                    width: Val::Px(EDITOR_WIDTH),
                    flex_direction: FlexDirection::Column,
                    padding: UiRect::all(Val::Px(10.0)),
                    row_gap: Val::Px(8.0),
                    border_radius: BorderRadius::all(Val::Px(6.0)),
                    ..default()
                },
                BackgroundColor(PANEL_BG),
                BorderColor::all(ACCENT),
                // A separate root, so it needs its own z to stay above the game's layers.
                GlobalZIndex(i32::MAX - 1),
                Pickable {
                    should_block_lower: true,
                    is_hoverable: true,
                },
                OverlayNode,
                EditorPanel,
            ))
            .with_children(|parent| {
                parent.spawn((
                    Node::default(),
                    label(font.as_ref(), &title, FONT_PX, MUTED, true),
                    OverlayNode,
                ));
                parent
                    .spawn((
                        Node {
                            flex_direction: FlexDirection::Column,
                            row_gap: Val::Px(6.0),
                            align_items: AlignItems::Stretch,
                            ..default()
                        },
                        OverlayNode,
                    ))
                    .with_children(|row| {
                        input_entity = row
                            .spawn((
                                Node {
                                    padding: UiRect::all(Val::Px(6.0)),
                                    ..default()
                                },
                                BackgroundColor(FIELD_BG),
                                BorderColor::all(MUTED),
                                Pickable::default(),
                                // Bevy's pointer focus resolver uses TabIndex even outside tab order.
                                TabIndex(-1),
                                TextInput,
                                EditableText {
                                    allow_newlines: false,
                                    ..default()
                                },
                                TextLayout::no_wrap(),
                                TextFont {
                                    font_size: FontSize::Px(FONT_PX),
                                    font: font_source(font.as_ref()),
                                    ..default()
                                },
                                TextColor(Color::WHITE),
                                TextCursorStyle::default(),
                                OverlayNode,
                                EditorInput,
                            ))
                            .observe(on_editor_key)
                            .id();
                        row.spawn((
                            Node::default(),
                            label(
                                font.as_ref(),
                                "Enter save / Esc cancel",
                                FONT_PX,
                                MUTED,
                                false,
                            ),
                            OverlayNode,
                        ));
                    });
            })
            .id();
        state.editor_panel = Some(panel);
        state.editor_input = Some(input_entity);
        focus.set(input_entity, FocusCause::Auto);
    } else if let Some(panel) = state.editor_panel.take() {
        if focus.get() == state.editor_input {
            focus.clear();
        }
        state.editor_input = None;
        commands.entity(panel).despawn();
    }
}

fn editor_placement(rect: Rect, window: Vec2) -> (f32, f32) {
    let below = rect.max.y + 8.0;
    let y = if below + EDITOR_HEIGHT <= window.y {
        below
    } else {
        (rect.min.y - EDITOR_HEIGHT - 8.0).max(8.0)
    };
    let x = rect
        .min
        .x
        .clamp(8.0, (window.x - EDITOR_WIDTH - 8.0).max(8.0));
    (x, y)
}

/// Catches keys that arrive in the same frame as an IME commit.
///
/// Typing a space, punctuation or Enter after a Hangul syllable makes the input method commit the
/// syllable and pass the key through. Both reach the app in one frame, but Bevy applies the commit
/// only in `PostUpdate`. Its key handling runs earlier, still sees the composition, and drops the
/// key. The stash keeps those keys so they can be replayed after the commit.
fn stash_keys_after_commit(
    mut ime: MessageReader<Ime>,
    mut keys: MessageReader<KeyboardInput>,
    focus: Res<InputFocus>,
    inputs: Query<&EditableText>,
    mut state: ResMut<OverlayState>,
) {
    let committed = ime
        .read()
        .any(|event| matches!(event, Ime::Commit { .. } | Ime::Disabled { .. }));
    let focused = focus
        .get()
        .filter(|entity| Some(*entity) == state.editor_input);
    let composing = focused
        .and_then(|entity| inputs.get(entity).ok())
        .is_some_and(EditableText::is_composing);
    let (true, true, Some(entity)) = (committed, composing, focused) else {
        keys.clear();
        return;
    };
    for input in keys.read() {
        if input.state == ButtonState::Pressed {
            state.deferred_keys.push((entity, input.clone()));
        }
    }
}

fn replay_stashed_keys(
    mut commands: Commands,
    mut state: ResMut<OverlayState>,
    windows: Query<Entity, With<PrimaryWindow>>,
) {
    if state.deferred_keys.is_empty() {
        return;
    }
    let Ok(window) = windows.single() else {
        state.deferred_keys.clear();
        return;
    };
    for (entity, input) in std::mem::take(&mut state.deferred_keys) {
        commands.trigger(FocusedInput::new(entity, input, window));
    }
}

fn on_editor_key(
    mut event: On<FocusedInput<KeyboardInput>>,
    mut inputs: Query<&mut EditableText>,
    keys: Res<ButtonInput<Key>>,
    key_codes: Res<ButtonInput<KeyCode>>,
    mut state: ResMut<OverlayState>,
) {
    let input = &event.input;
    if input.state != ButtonState::Pressed {
        return;
    }
    let Ok(mut editable) = inputs.get_mut(event.focused_entity) else {
        return;
    };
    if editable.is_composing() {
        return;
    }
    let ctrl_pressed = keys.pressed(Key::Control)
        || key_codes.any_pressed([KeyCode::ControlLeft, KeyCode::ControlRight]);
    let super_pressed = keys.pressed(Key::Super)
        || key_codes.any_pressed([KeyCode::SuperLeft, KeyCode::SuperRight]);
    let alt_pressed =
        keys.pressed(Key::Alt) || key_codes.any_pressed([KeyCode::AltLeft, KeyCode::AltRight]);
    let shift_pressed = keys.pressed(Key::Shift)
        || key_codes.any_pressed([KeyCode::ShiftLeft, KeyCode::ShiftRight]);

    let (command_pressed, other_command_pressed, native_command_key) = if cfg!(target_os = "macos")
    {
        (super_pressed, ctrl_pressed, Key::Super)
    } else {
        (ctrl_pressed, super_pressed, Key::Control)
    };

    if command_pressed
        && !other_command_pressed
        && !alt_pressed
        && !shift_pressed
        && let Some((shortcut_char, edit)) = clipboard_shortcut_for_key_code(input.key_code)
    {
        // `bevy_ui_widgets::TextInputPlugin` handles Ctrl/Cmd + A/C/X/V when `ButtonInput<Key>`
        // reports the logical modifier and `logical_key` is a matching ASCII letter or a non-ASCII
        // character. It misses ASCII control characters (e.g. `\u{3}`/`\u{16}` sent by some X11 or
        // Wayland setups), `Key::Unidentified`, and events where only the physical modifier key
        // code is pressed. Queue the edit here only in those fallback cases so shortcuts never
        // fire twice.
        let handled_by_text_input = keys.pressed(native_command_key)
            && match &input.logical_key {
                Key::Character(c) if c.is_ascii() => c.eq_ignore_ascii_case(shortcut_char),
                Key::Character(_) => true,
                _ => false,
            };
        if !handled_by_text_input {
            editable.queue_edit(edit);
        }
        event.propagate(false);
        return;
    }

    let modified = ctrl_pressed || super_pressed || alt_pressed;
    match &input.logical_key {
        Key::Enter if !modified => {
            event.propagate(false);
            state.editor_action = Some(EditorAction::Submit);
        }
        Key::Escape => state.editor_action = Some(EditorAction::Cancel),
        _ => {}
    }
}

fn clipboard_shortcut_for_key_code(key_code: KeyCode) -> Option<(&'static str, TextEdit)> {
    match key_code {
        KeyCode::KeyA => Some(("a", TextEdit::SelectAll)),
        KeyCode::KeyC => Some(("c", TextEdit::Copy)),
        KeyCode::KeyX => Some(("x", TextEdit::Cut)),
        KeyCode::KeyV => Some(("v", TextEdit::Paste)),
        _ => None,
    }
}

/// Replaces pasted line breaks with spaces in the single-line note field so pasted multi-line
/// snippets remain visible on one line instead of hiding behind `TextLayout::no_wrap()`.
fn flatten_editor_newlines(mut editors: Query<&mut EditableText, With<EditorInput>>) {
    for mut editable in &mut editors {
        if editable.allow_newlines || editable.is_composing() {
            continue;
        }
        let current = editable.value().to_string();
        if !current.contains(['\r', '\n']) {
            continue;
        }
        let flattened = flatten_single_line(&current);
        editable.editor_mut().set_text(&flattened);
        editable.queue_edit(TextEdit::TextEnd(false));
    }
}

fn flatten_single_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                }
                if !out.ends_with(' ') && !out.is_empty() && chars.peek().is_some() {
                    out.push(' ');
                }
            }
            '\n' => {
                if !out.ends_with(' ') && !out.is_empty() && chars.peek().is_some() {
                    out.push(' ');
                }
            }
            _ => out.push(ch),
        }
    }
    out
}

fn update_pins(
    mut commands: Commands,
    mut state: ResMut<OverlayState>,
    config: Res<Config>,
    pins_root: Query<Entity, With<PinsRoot>>,
    targets: GameNodes,
    mut pins: Query<(Entity, &Pin, &mut Node)>,
    windows: Query<&Window, With<PrimaryWindow>>,
) {
    let scale = windows.single().map_or(1.0, Window::scale_factor);
    if let Ok(root) = pins_root.single()
        && let Some((target, seq)) = state.pending_pin.take()
    {
        commands
            .spawn((
                ChildOf(root),
                Node {
                    position_type: PositionType::Absolute,
                    width: Val::Px(PIN_SIZE),
                    height: Val::Px(PIN_SIZE),
                    align_items: AlignItems::Center,
                    justify_content: JustifyContent::Center,
                    border_radius: BorderRadius::all(Val::Px(PIN_SIZE / 2.0)),
                    ..default()
                },
                BackgroundColor(ACCENT),
                Pickable::IGNORE,
                Pin { target },
                OverlayNode,
            ))
            .with_child((
                Node::default(),
                label(
                    config.font.as_ref(),
                    &seq.to_string(),
                    FONT_PX,
                    Color::BLACK,
                    false,
                ),
                OverlayNode,
            ));
    }
    for (entity, pin, mut node) in &mut pins {
        match targets.get(pin.target) {
            Ok((_, computed, transform, _, _)) => {
                let rect = inspect::node_rect(computed, transform, scale);
                // Sit just left of the target so the pin never covers its content.
                node.left = Val::Px((rect.min.x - PIN_SIZE - 4.0).max(0.0));
                node.top = Val::Px((rect.center().y - PIN_SIZE / 2.0).max(0.0));
            }
            Err(_) => {
                commands.entity(entity).despawn();
            }
        }
    }
}

fn update_tooltip(
    state: ResMut<OverlayState>,
    windows: Query<&Window, With<PrimaryWindow>>,
    mut tooltips: Query<(&ComputedNode, &mut Node, &mut Visibility), With<Tooltip>>,
    mut labels: Query<&mut Text, With<TooltipLabel>>,
) {
    let Ok((computed, mut node, mut visibility)) = tooltips.single_mut() else {
        return;
    };
    let Some(target) = state
        .hover_target
        .as_ref()
        .filter(|_| state.visible && state.inspecting && state.editor_panel.is_none())
    else {
        *visibility = Visibility::Hidden;
        return;
    };
    if let Ok(mut span) = labels.single_mut() {
        let text = target.summary();
        if span.0 != text {
            span.0 = text;
        }
    }
    *visibility = Visibility::Visible;
    let Some(window) = windows.single().ok() else {
        return;
    };
    let Some(cursor) = window.cursor_position() else {
        return;
    };
    let size = computed.size / window.scale_factor();
    let x = (cursor.x + 18.0)
        .min(window.width() - size.x - 8.0)
        .max(8.0);
    let y = (cursor.y + 22.0)
        .min(window.height() - size.y - 8.0)
        .max(8.0);
    node.left = Val::Px(x);
    node.top = Val::Px(y);
}

#[cfg(test)]
mod tests {
    use std::fmt::Debug;

    use bevy::{
        camera::{CameraPlugin, ComputedCameraValues, RenderTargetInfo},
        image::{ImagePlugin, TextureAtlasPlugin},
        input::InputPlugin,
        input_focus::{InputDispatchPlugin, InputFocusPlugin},
        mesh::MeshPlugin,
        picking::{DefaultPickingPlugins, events::PointerPress},
        text::TextPlugin,
        ui::{
            UiPlugin,
            picking_backend::{UiPickingCamera, UiPickingSettings},
        },
        window::{CursorMoved, WindowEvent},
    };

    use super::*;

    #[derive(Resource, Default)]
    struct HostPresses(u32);

    #[test]
    fn note_field_reclaims_focus_without_pressing_the_host() -> Result<(), BevyError> {
        for require_markers in [false, true] {
            check_note_field_focus(require_markers)
                .map_err(|error| format!("require_markers={require_markers}: {error}"))?;
        }
        Ok(())
    }

    fn check_note_field_focus(require_markers: bool) -> Result<(), BevyError> {
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            ImagePlugin::default(),
            TextureAtlasPlugin,
            WindowPlugin::default(),
            InputPlugin,
            InputFocusPlugin,
            InputDispatchPlugin,
            TransformPlugin,
            MeshPlugin,
            CameraPlugin,
            TextPlugin,
            UiPlugin,
            DefaultPickingPlugins,
            UiDebuggerPlugin::default(),
        ))
        .init_resource::<HostPresses>()
        .insert_resource(UiPickingSettings { require_markers });
        let (window, resolution) = app
            .world_mut()
            .query_filtered::<(Entity, &Window), With<PrimaryWindow>>()
            .single(app.world())
            .map(|(entity, window)| (entity, window.resolution.clone()))?;
        app.world_mut().spawn((
            Camera2d,
            UiPickingCamera,
            Camera {
                computed: ComputedCameraValues {
                    target_info: Some(RenderTargetInfo {
                        physical_size: resolution.physical_size(),
                        scale_factor: resolution.scale_factor(),
                    }),
                    ..default()
                },
                ..default()
            },
        ));
        app.world_mut()
            .spawn((
                Node {
                    width: Val::Percent(100.0),
                    height: Val::Percent(100.0),
                    ..default()
                },
                Pickable::default(),
            ))
            .observe(|_: On<PointerPress>, mut presses: ResMut<HostPresses>| presses.0 += 1);
        app.update();

        let state = app.world().resource::<OverlayState>();
        let pencil = state.pencil.ok_or("inspector button missing")?;
        let game_note = state.game_note.ok_or("game note button missing")?;
        let outside = Vec2::splat(32.0);
        check_eq(
            click(&mut app, window, outside)?,
            true,
            "ordinary mouse press",
        )?;
        check_eq(
            app.world().resource::<HostPresses>().0,
            1,
            "host press count",
        )?;

        let pencil = center(&app, pencil)?;
        click(&mut app, window, pencil)?;
        let game_note = center(&app, game_note)?;
        click(&mut app, window, game_note)?;
        let input = app
            .world()
            .resource::<OverlayState>()
            .editor_input
            .ok_or("editor missing")?;
        let field = center(&app, input)?;
        let node = app
            .world()
            .entity(input)
            .get::<ComputedNode>()
            .ok_or("field layout missing")?;
        let left_padding = f32::midpoint(-node.size().x / 2.0, node.content_box().min.x);
        let padding = field + Vec2::X * left_padding;
        check_eq(
            app.world().resource::<InputFocus>().get(),
            Some(input),
            "editor focus",
        )?;

        for (position, previous, expected) in [(field, "", "a"), (padding, "a", "aa")] {
            click(&mut app, window, outside)?;
            check_eq(
                app.world().resource::<InputFocus>().get(),
                None,
                "focus after outside click",
            )?;
            type_a(&mut app, window);
            check_eq(value(&app, input)?.as_str(), previous, "unfocused draft")?;

            check_eq(
                click(&mut app, window, position)?,
                false,
                "host mouse press during refocus",
            )?;
            check_eq(
                app.world().resource::<InputFocus>().get(),
                Some(input),
                "editor focus",
            )?;
            check_eq(
                app.world().resource::<UiDebuggerInput>().0,
                true,
                "debugger input ownership",
            )?;
            check_eq(
                app.world().resource::<HostPresses>().0,
                1,
                "host press count",
            )?;
            type_a(&mut app, window);
            check_eq(value(&app, input)?.as_str(), expected, "refocused draft")?;
        }
        Ok(())
    }

    fn check_eq<T: PartialEq + Debug>(
        actual: T,
        expected: T,
        label: &str,
    ) -> Result<(), BevyError> {
        if actual == expected {
            Ok(())
        } else {
            Err(format!("{label}: expected {expected:?}, got {actual:?}").into())
        }
    }

    fn center(app: &App, entity: Entity) -> Result<Vec2, BevyError> {
        let transform = app
            .world()
            .entity(entity)
            .get::<UiGlobalTransform>()
            .ok_or("UI transform missing")?;
        Ok(transform.transform_point2(Vec2::ZERO))
    }

    fn value(app: &App, entity: Entity) -> Result<String, BevyError> {
        Ok(app
            .world()
            .entity(entity)
            .get::<EditableText>()
            .ok_or("editable text missing")?
            .value()
            .to_string())
    }

    fn click(app: &mut App, window: Entity, position: Vec2) -> Result<bool, BevyError> {
        app.world_mut()
            .get_mut::<Window>(window)
            .ok_or("window missing")?
            .set_physical_cursor_position(Some(position.as_dvec2()));
        app.world_mut()
            .write_message(WindowEvent::CursorMoved(CursorMoved {
                window,
                position,
                delta: None,
            }));
        app.update();
        let mut host_pressed = false;
        for state in [ButtonState::Pressed, ButtonState::Released] {
            let input = MouseButtonInput {
                button: MouseButton::Left,
                state,
                window,
            };
            app.world_mut().write_message(input);
            app.world_mut().write_message(WindowEvent::from(input));
            app.update();
            host_pressed |= app
                .world()
                .resource::<ButtonInput<MouseButton>>()
                .just_pressed(MouseButton::Left);
        }
        Ok(host_pressed)
    }

    fn type_a(app: &mut App, window: Entity) {
        for state in [ButtonState::Pressed, ButtonState::Released] {
            app.world_mut().write_message(KeyboardInput {
                key_code: KeyCode::KeyA,
                logical_key: Key::Character("a".into()),
                state,
                text: state.is_pressed().then(|| "a".into()),
                repeat: false,
                window,
            });
        }
        app.update();
    }

    fn press_ctrl_combo(
        app: &mut App,
        window: Entity,
        key_code: KeyCode,
        logical_key: Key,
        with_logical_ctrl: bool,
    ) {
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::ControlLeft);
        if with_logical_ctrl {
            app.world_mut()
                .resource_mut::<ButtonInput<Key>>()
                .press(Key::Control);
        }
        app.world_mut().write_message(KeyboardInput {
            key_code,
            logical_key: logical_key.clone(),
            state: ButtonState::Pressed,
            text: None,
            repeat: false,
            window,
        });
        app.update();
        app.world_mut().write_message(KeyboardInput {
            key_code,
            logical_key,
            state: ButtonState::Released,
            text: None,
            repeat: false,
            window,
        });
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .release(KeyCode::ControlLeft);
        if with_logical_ctrl {
            app.world_mut()
                .resource_mut::<ButtonInput<Key>>()
                .release(Key::Control);
        }
        app.update();
    }

    #[test]
    fn editor_handles_ctrl_select_copy_paste_for_ascii_and_control_chars() -> Result<(), BevyError>
    {
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            ImagePlugin::default(),
            TextureAtlasPlugin,
            WindowPlugin::default(),
            InputPlugin,
            InputFocusPlugin,
            InputDispatchPlugin,
            TransformPlugin,
            MeshPlugin,
            CameraPlugin,
            TextPlugin,
            UiPlugin,
            DefaultPickingPlugins,
            UiDebuggerPlugin::default(),
        ));
        let (window, resolution) = app
            .world_mut()
            .query_filtered::<(Entity, &Window), With<PrimaryWindow>>()
            .single(app.world())
            .map(|(entity, window)| (entity, window.resolution.clone()))?;
        app.world_mut().spawn((
            Camera2d,
            UiPickingCamera,
            Camera {
                computed: ComputedCameraValues {
                    target_info: Some(RenderTargetInfo {
                        physical_size: resolution.physical_size(),
                        scale_factor: resolution.scale_factor(),
                    }),
                    ..default()
                },
                ..default()
            },
        ));
        app.update();

        let state = app.world().resource::<OverlayState>();
        let pencil = state.pencil.ok_or("inspector button missing")?;
        let game_note = state.game_note.ok_or("game note button missing")?;
        let pencil_pos = center(&app, pencil)?;
        click(&mut app, window, pencil_pos)?;
        let game_note_pos = center(&app, game_note)?;
        click(&mut app, window, game_note_pos)?;
        let input = app
            .world()
            .resource::<OverlayState>()
            .editor_input
            .ok_or("editor missing")?;

        // Ensure normal ASCII `Ctrl+V` doesn't paste twice and control-char `Ctrl+A`/`Ctrl+C`/`Ctrl+V`
        // (e.g. `\u{1}`, `\u{3}`, `\u{16}` sent by some Wayland/X11 backends) work cleanly.
        type_a(&mut app, window);
        check_eq(value(&app, input)?.as_str(), "a", "typed initial char")?;

        // Select all using ASCII control-char `\u{1}` and copy via `\u{3}`.
        press_ctrl_combo(
            &mut app,
            window,
            KeyCode::KeyA,
            Key::Character("\u{1}".into()),
            true,
        );
        press_ctrl_combo(
            &mut app,
            window,
            KeyCode::KeyC,
            Key::Character("\u{3}".into()),
            true,
        );
        // Move to end, paste once via normal `'v'`, then once via control-char `\u{16}`.
        app.world_mut()
            .get_mut::<EditableText>(input)
            .ok_or("editable missing")?
            .queue_edit(TextEdit::TextEnd(false));
        app.update();

        // Only assert OS/clipboard round-trip when a clipboard backend is active in this env.
        let clipboard_supported = {
            let mut clip = app.world_mut().resource_mut::<bevy::clipboard::Clipboard>();
            clip.set_text("hello\nworld").is_ok()
        };
        if clipboard_supported {
            press_ctrl_combo(
                &mut app,
                window,
                KeyCode::KeyV,
                Key::Character("v".into()),
                true,
            );
            check_eq(
                value(&app, input)?.as_str(),
                "ahello world",
                "single-line paste via normal Ctrl+V",
            )?;
            press_ctrl_combo(
                &mut app,
                window,
                KeyCode::KeyA,
                Key::Unidentified(bevy::input::keyboard::NativeKey::Unidentified),
                false,
            );
            press_ctrl_combo(
                &mut app,
                window,
                KeyCode::KeyC,
                Key::Character("\u{3}".into()),
                true,
            );
            app.world_mut()
                .get_mut::<EditableText>(input)
                .ok_or("editable missing")?
                .clear();
            app.update();
            press_ctrl_combo(
                &mut app,
                window,
                KeyCode::KeyV,
                Key::Character("\u{16}".into()),
                true,
            );
            check_eq(
                value(&app, input)?.as_str(),
                "ahello world",
                "paste via control-char Ctrl+V",
            )?;
        }

        check_eq(
            flatten_single_line("line1\r\nline2\n\nline3\n").as_str(),
            "line1 line2 line3",
            "newline flattening",
        )?;
        Ok(())
    }
}
