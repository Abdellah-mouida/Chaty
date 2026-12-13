const BRAILLE_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const ARC_FRAMES: [&str; 4] = ["◜", "◠", "◝", "◞"];
const PULSE_FRAMES: [&str; 4] = ["●", "◉", "○", "◉"];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoadingOperations {
    pub initializing_runtime: bool,
    pub authenticating: bool,
    pub loading_models: bool,
    pub loading_history: bool,
    pub sending_message: bool,
    pub generating_response: bool,
    pub mcp_connecting: bool,
    pub mcp_tool_running: bool,
    pub compacting_context: bool,
    pub workspace_busy: bool,
    pub importing_history: bool,
    pub searching: bool,
}

impl LoadingOperations {
    pub fn any_active(&self) -> bool {
        self.initializing_runtime
            || self.authenticating
            || self.loading_models
            || self.loading_history
            || self.sending_message
            || self.generating_response
            || self.mcp_connecting
            || self.mcp_tool_running
            || self.compacting_context
            || self.workspace_busy
            || self.importing_history
            || self.searching
    }

    pub fn clear_all(&mut self) {
        *self = Self::default();
    }

    pub fn active_label(&self) -> Option<&'static str> {
        if self.initializing_runtime {
            Some("Initializing runtime")
        } else if self.authenticating {
            Some("Authenticating")
        } else if self.sending_message {
            Some("Sending message")
        } else if self.generating_response {
            Some("Generating")
        } else if self.compacting_context {
            Some("Compacting context")
        } else if self.workspace_busy {
            Some("Workspace task")
        } else if self.mcp_tool_running {
            Some("Running MCP tool")
        } else if self.mcp_connecting {
            Some("Connecting MCP")
        } else if self.loading_models {
            Some("Loading models")
        } else if self.importing_history {
            Some("Importing archive")
        } else if self.loading_history {
            Some("Loading history")
        } else if self.searching {
            Some("Searching")
        } else {
            None
        }
    }
}

/// Lightweight, event-driven animation controller driven by the single main loop tick.
/// Pauses automatically when no operation is active, when reduced motion is enabled,
/// or when the terminal loses focus.
#[derive(Debug, Clone)]
pub struct AnimationState {
    pub ops: LoadingOperations,
    pub frame: usize,
    pub reduced_motion: bool,
    pub terminal_focused: bool,
}

impl Default for AnimationState {
    fn default() -> Self {
        Self {
            ops: LoadingOperations::default(),
            frame: 0,
            reduced_motion: false,
            terminal_focused: true,
        }
    }
}

impl AnimationState {
    pub fn is_animating(&self) -> bool {
        self.ops.any_active() && !self.reduced_motion && self.terminal_focused
    }

    /// Advances the frame counter only when an animation is actively running.
    /// Returns `true` if a visual frame changed and should be redrawn.
    pub fn tick(&mut self) -> bool {
        if self.is_animating() {
            self.frame = self.frame.wrapping_add(1);
            true
        } else {
            false
        }
    }

    pub fn braille(&self) -> &'static str {
        if !self.ops.any_active() {
            return "●";
        }
        if self.reduced_motion || !self.terminal_focused {
            return "◌";
        }
        BRAILLE_FRAMES[self.frame % BRAILLE_FRAMES.len()]
    }

    pub fn arc(&self) -> &'static str {
        if !self.ops.any_active() {
            return "●";
        }
        if self.reduced_motion || !self.terminal_focused {
            return "◌";
        }
        ARC_FRAMES[self.frame % ARC_FRAMES.len()]
    }

    pub fn pulse(&self) -> &'static str {
        if !self.ops.any_active() {
            return "●";
        }
        if self.reduced_motion || !self.terminal_focused {
            return "◌";
        }
        PULSE_FRAMES[self.frame % PULSE_FRAMES.len()]
    }
}
