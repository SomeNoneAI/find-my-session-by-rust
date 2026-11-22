//! Single source of truth for shared presentation defaults across CLI and MCP.

// search and latest
pub const SEARCH_LIMIT_DEFAULT: usize = 10;
pub const LATEST_LIMIT_DEFAULT: usize = 1;

// show digest
pub const SHOW_MESSAGES_DEFAULT: usize = 2;
pub const SHOW_CHARS_DEFAULT: usize = 600;
pub const SHOW_SUMMARY_CHARS_DEFAULT: usize = 1000;

// prompts; 0 means full text / no limit
pub const PROMPTS_CHARS_DEFAULT: usize = 0;
pub const PROMPTS_LIMIT_DEFAULT: usize = 0;
pub const PROMPTS_OFFSET_DEFAULT: usize = 0;
