//! Data-driven keymap, Blender-flavored.
//!
//! Every binding lives in `OctansApp::keymap` as data — `(key, modifiers) → KeyAction` — instead
//! of hardcoded `if key_pressed` checks, so the help window can list them from one source of
//! truth and a future **keybind editor** (planned; see help) can remap them at runtime by
//! mutating the same table.

use crate::{OctansApp, RunState};
use eframe::egui;

/// Everything a key can do. Kept UI-free so bindings are pure data.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KeyAction {
    DeleteSelected,
    Duplicate,
    SelectAll,
    DeselectAll,
    FitView,
    /// Collapse/expand the selected composite container (Blender's H).
    ToggleCollapse,
    /// Tab: descend into the selected composite's body, or climb out one level.
    EnterGroup,
    /// Show/hide the right side panel (Blender's N panel).
    TogglePanel,
    TogglePlay,
    /// Mute/bypass the selected node(s) (Blender's M).
    ToggleMute,
    /// Connect the selected nodes left→right by type (Blender's F make-links).
    MakeLinks,
    /// Frame the current selection into a labeled box (Blender's Ctrl+J).
    FrameSelected,
    /// Capture the selection as a group template (Blender's Ctrl+G).
    GroupSelected,
    /// Copy / paste the selected subgraph (with internal edges).
    Copy,
    Paste,
    /// Toggle an inline output preview on the selected node(s) (Blender's node preview).
    TogglePreview,
    /// Open the find/select overlay (Ctrl+F).
    Find,
    Undo,
    Redo,
    /// Grow the selection to the whole connected island (Blender's L).
    SelectLinked,
    /// Frame the viewport on the current selection (Blender's Numpad-Period).
    ViewSelected,
    /// Rename the active node inline (Blender's F2).
    Rename,
    /// Arm box-select: the next canvas drag rubber-bands (replace) instead of panning (Blender's B).
    BoxSelect,
    /// Keyboard grab/move the selection (Blender's G).
    Grab,
    /// Delete the selection but reconnect its through-wire (Blender's Ctrl+X dissolve).
    Dissolve,
    /// Arm the knife: the next left-drag cuts crossed wires (Blender's K; also Ctrl+RMB).
    Knife,
    /// Open the searchable add-node menu at the viewport centre (Blender's F3 operator search).
    Search,
    /// Inline a selected group composite's body into the parent graph (Blender's Ctrl+Alt+G).
    Ungroup,
}

#[derive(Clone)]
pub struct Keybind {
    pub key: egui::Key,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub action: KeyAction,
    pub desc: &'static str,
}

fn kb(key: egui::Key, mods: (bool, bool, bool), action: KeyAction, desc: &'static str) -> Keybind {
    Keybind {
        key,
        ctrl: mods.0,
        shift: mods.1,
        alt: mods.2,
        action,
        desc,
    }
}

/// The Blender-like defaults.
pub fn default_keymap() -> Vec<Keybind> {
    use egui::Key::*;
    use KeyAction::*;
    vec![
        kb(
            X,
            (false, false, false),
            DeleteSelected,
            "delete selected node",
        ),
        kb(
            Delete,
            (false, false, false),
            DeleteSelected,
            "delete selected node",
        ),
        kb(
            D,
            (false, true, false),
            Duplicate,
            "duplicate selected node",
        ),
        kb(
            D,
            (true, false, false),
            Duplicate,
            "duplicate selected node",
        ),
        kb(A, (false, false, false), SelectAll, "select all nodes"),
        kb(A, (false, false, true), DeselectAll, "deselect all"),
        kb(
            Home,
            (false, false, false),
            FitView,
            "fit the graph in view",
        ),
        kb(
            F,
            (false, false, false),
            MakeLinks,
            "connect selected nodes (left→right by type)",
        ),
        kb(
            J,
            (true, false, false),
            FrameSelected,
            "frame selected into a labeled box",
        ),
        kb(
            G,
            (true, false, false),
            GroupSelected,
            "group selected into a template",
        ),
        kb(
            C,
            (true, false, false),
            KeyAction::Copy,
            "copy selected subgraph",
        ),
        kb(
            V,
            (true, false, false),
            KeyAction::Paste,
            "paste at the last add-menu cursor",
        ),
        kb(
            H,
            (false, false, false),
            ToggleCollapse,
            "collapse/expand the selected container",
        ),
        kb(
            Tab,
            (false, false, false),
            EnterGroup,
            "enter the selected group/loop, or exit one level",
        ),
        kb(
            N,
            (false, false, false),
            TogglePanel,
            "show/hide the properties panel",
        ),
        kb(Space, (false, false, false), TogglePlay, "play / stop"),
        kb(
            P,
            (false, false, false),
            TogglePreview,
            "toggle inline output preview on selection",
        ),
        kb(
            M,
            (false, false, false),
            ToggleMute,
            "mute / bypass selected node(s)",
        ),
        kb(F, (true, false, false), Find, "find / select nodes by name"),
        kb(Z, (true, false, false), Undo, "undo"),
        kb(Z, (true, true, false), Redo, "redo"),
        kb(Y, (true, false, false), Redo, "redo"),
        kb(
            L,
            (false, false, false),
            SelectLinked,
            "select linked (grow to the connected island)",
        ),
        kb(
            Period,
            (false, false, false),
            ViewSelected,
            "frame the view on the selection",
        ),
        kb(F2, (false, false, false), Rename, "rename the active node"),
        kb(
            B,
            (false, false, false),
            BoxSelect,
            "box-select: next drag rubber-bands",
        ),
        kb(
            G,
            (false, false, false),
            Grab,
            "grab/move the selection (X/Y to lock axis)",
        ),
        kb(
            X,
            (true, false, false),
            Dissolve,
            "delete selected but reconnect its wire",
        ),
        kb(
            K,
            (false, false, false),
            Knife,
            "knife: next drag cuts crossed wires (or Ctrl+RMB)",
        ),
        kb(
            F3,
            (false, false, false),
            Search,
            "search & add a node (type to filter; picks land in view)",
        ),
        kb(
            G,
            (true, false, true),
            Ungroup,
            "ungroup: inline the selected group's body into the graph",
        ),
    ]
}

impl OctansApp {
    /// Dispatch this frame's keyboard input through the keymap. Suppressed while a text widget
    /// wants the keyboard. Editing keys act on the current document — which may be a group body
    /// you've recursed into (Tab).
    pub(crate) fn handle_keys(&mut self, ctx: &egui::Context) {
        if ctx.wants_keyboard_input() {
            return;
        }
        // During a modal grab (G), the keyboard belongs to the move (X/Y axis lock, Enter/Esc) —
        // handled in `tick_grab`. Suppress the global keymap so e.g. X doesn't delete the nodes
        // being moved. Also suppress while an inline rename is capturing text.
        if self.move_mode.is_some() || self.rename_active.is_some() {
            return;
        }
        // egui-winit turns Ctrl+C / Ctrl+V / Ctrl+X into Copy / Paste / Cut EVENTS and swallows the
        // raw key press, so the keymap's Ctrl+C/V/X bindings below can never fire. Handle the
        // events directly (only reached when no text widget wants the keyboard — see the guard
        // above). Ctrl+X = Blender's dissolve (delete but heal the wire); Paste's OS text is
        // ignored (we paste our in-memory subgraph).
        let (do_copy, do_cut, paste_text) = ctx.input(|i| {
            let (mut c, mut x, mut v) = (false, false, None);
            for e in &i.events {
                match e {
                    egui::Event::Copy => c = true,
                    egui::Event::Cut => x = true,
                    egui::Event::Paste(s) => v = Some(s.clone()),
                    _ => {}
                }
            }
            (c, x, v)
        });
        if do_copy {
            self.copy_selection();
            // Mirror the copied subgraph to the OS clipboard so another Octans window can paste it.
            if let Some(t) = self.clipboard_to_text() {
                ctx.copy_text(t);
            }
        }
        if do_cut {
            self.dissolve_selection();
        }
        if let Some(text) = paste_text {
            // Prefer an Octans doc from the OS clipboard (cross-window paste); otherwise fall back
            // to whatever's in the in-memory clipboard (same-session copy).
            self.load_clipboard_from_text(&text);
            self.paste_clipboard();
        }
        let fired: Vec<KeyAction> = ctx.input(|i| {
            self.keymap
                .iter()
                .filter(|b| {
                    i.key_pressed(b.key)
                        && i.modifiers.command == b.ctrl
                        && i.modifiers.shift == b.shift
                        && i.modifiers.alt == b.alt
                })
                .map(|b| b.action)
                .collect()
        });
        for action in fired {
            match action {
                KeyAction::DeleteSelected => self.delete_selection(),
                KeyAction::Duplicate => self.duplicate_selection(),
                KeyAction::SelectAll => {
                    self.sel_set = self
                        .view
                        .nodes
                        .iter()
                        .filter(|n| !n.dead)
                        .map(|n| n.id.0)
                        .collect();
                    self.selected = None;
                }
                KeyAction::DeselectAll => {
                    self.sel_set.clear();
                    self.selected = None;
                    self.body_sel = None;
                }
                KeyAction::FitView => self.fit_view(),
                KeyAction::ToggleCollapse => {
                    // Composite → collapse the container; plain node → collapse to a header bar
                    // (Blender's H), hiding unconnected sockets, for the whole selection.
                    let targets: Vec<usize> = self.selection_ids();
                    for id in targets {
                        if self.composite_branches.contains_key(&id) {
                            if !self.collapsed.remove(&id) {
                                self.collapsed.insert(id);
                            }
                        } else if !self.node_collapsed.remove(&id) {
                            self.node_collapsed.insert(id);
                        }
                    }
                    self.relayout();
                }
                KeyAction::TogglePreview => {
                    for id in self.selection_ids() {
                        if !self.previewed.remove(&id) {
                            self.previewed.insert(id);
                        }
                    }
                }
                KeyAction::Find => self.show_find = true,
                KeyAction::EnterGroup => {
                    // Tab: descend into the selected composite, or climb out one level.
                    match self.selected {
                        Some(sel) if self.composite_branches.contains_key(&sel.0) => {
                            self.enter_request = Some(sel.0);
                        }
                        _ if !self.edit_stack.is_empty() => self.pop_level(),
                        _ => {}
                    }
                }
                KeyAction::TogglePanel => self.show_right_panel = !self.show_right_panel,
                KeyAction::ToggleMute => self.toggle_mute_selected(),
                KeyAction::MakeLinks => self.make_links_selected(),
                KeyAction::FrameSelected => self.frame_selected(),
                KeyAction::GroupSelected => self.capture_selection(),
                KeyAction::Copy => self.copy_selection(),
                KeyAction::Paste => self.paste_clipboard(),
                KeyAction::TogglePlay => {
                    self.run = if self.run == RunState::Playing {
                        RunState::Stopped
                    } else {
                        RunState::Playing
                    };
                }
                KeyAction::Undo => self.undo(),
                KeyAction::Redo => self.redo(),
                KeyAction::SelectLinked => self.select_linked(),
                KeyAction::ViewSelected => self.fit_selection(),
                KeyAction::Rename => {
                    if let Some(sel) = self.selected {
                        let cur = self.node_labels.get(&sel.0).cloned().unwrap_or_default();
                        self.rename_active = Some((sel.0, cur));
                    }
                }
                KeyAction::BoxSelect => self.box_arm = true,
                KeyAction::Grab => self.begin_grab(),
                KeyAction::Dissolve => self.dissolve_selection(),
                KeyAction::Knife => self.knife_arm = true,
                KeyAction::Search => {
                    // Open the add menu near the viewport centre; the chosen node lands there.
                    let center = self.view_center_world();
                    let screen = (self.canvas_size * 0.5).to_pos2();
                    self.add_menu_at = Some((screen, center));
                    self.add_menu_filter.clear();
                    self.pending_wire = None;
                    self.last_cursor_world = center;
                }
                KeyAction::Ungroup => self.ungroup_selected(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_keymap_is_blender_flavored_and_conflict_free() {
        let km = default_keymap();
        // No two bindings share the exact same chord.
        for (i, a) in km.iter().enumerate() {
            for b in &km[i + 1..] {
                assert!(
                    !(a.key == b.key && a.ctrl == b.ctrl && a.shift == b.shift && a.alt == b.alt),
                    "duplicate chord on {:?}",
                    a.key
                );
            }
        }
        // The Blender staples are present.
        let has =
            |k: egui::Key, action: KeyAction| km.iter().any(|b| b.key == k && b.action == action);
        assert!(has(egui::Key::X, KeyAction::DeleteSelected));
        assert!(has(egui::Key::A, KeyAction::SelectAll));
        assert!(has(egui::Key::Tab, KeyAction::EnterGroup));
        assert!(has(egui::Key::N, KeyAction::TogglePanel));
        assert!(has(egui::Key::H, KeyAction::ToggleCollapse));
    }
}
