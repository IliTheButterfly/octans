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
    /// Open/close the fullscreen editor for the selected composite (Blender's Tab into a group).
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
            "enter/leave the selected composite (fullscreen)",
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
    ]
}

impl OctansApp {
    /// Dispatch this frame's keyboard input through the keymap. Suppressed while a text widget
    /// wants the keyboard; destructive/selection actions are also suppressed while the
    /// fullscreen editor is open (it has its own delete/Esc handling).
    pub(crate) fn handle_keys(&mut self, ctx: &egui::Context) {
        if ctx.wants_keyboard_input() {
            return;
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
            let fullscreen = self.expanded.is_some();
            match action {
                KeyAction::DeleteSelected if !fullscreen => {
                    if let Some(sel) = self.selected {
                        self.delete_node(sel);
                    }
                }
                KeyAction::Duplicate if !fullscreen => self.duplicate_selection(),
                KeyAction::SelectAll if !fullscreen => {
                    self.sel_set = self
                        .view
                        .nodes
                        .iter()
                        .filter(|n| !n.dead)
                        .map(|n| n.id.0)
                        .collect();
                    self.selected = None;
                }
                KeyAction::DeselectAll if !fullscreen => {
                    self.sel_set.clear();
                    self.selected = None;
                    self.body_sel = None;
                }
                KeyAction::FitView if !fullscreen => self.fit_view(),
                KeyAction::ToggleCollapse if !fullscreen => {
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
                KeyAction::TogglePreview if !fullscreen => {
                    for id in self.selection_ids() {
                        if !self.previewed.remove(&id) {
                            self.previewed.insert(id);
                        }
                    }
                }
                KeyAction::Find => self.show_find = true,
                KeyAction::EnterGroup => {
                    if fullscreen {
                        self.expanded = None;
                        self.fs_wire = None;
                    } else if let Some(sel) = self.selected {
                        if self.composite_branches.contains_key(&sel.0) {
                            self.expanded = Some(sel.0);
                            self.branch_tab = 0;
                        }
                    }
                }
                KeyAction::TogglePanel => self.show_right_panel = !self.show_right_panel,
                KeyAction::ToggleMute if !fullscreen => self.toggle_mute_selected(),
                KeyAction::MakeLinks if !fullscreen => self.make_links_selected(),
                KeyAction::FrameSelected if !fullscreen => self.frame_selected(),
                KeyAction::GroupSelected if !fullscreen => self.capture_selection(),
                KeyAction::Copy if !fullscreen => self.copy_selection(),
                KeyAction::Paste if !fullscreen => self.paste_clipboard(),
                KeyAction::TogglePlay => {
                    self.run = if self.run == RunState::Playing {
                        RunState::Stopped
                    } else {
                        RunState::Playing
                    };
                }
                KeyAction::Undo => self.undo(),
                KeyAction::Redo => self.redo(),
                _ => {}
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
