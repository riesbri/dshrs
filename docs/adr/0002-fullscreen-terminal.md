# 0002: Fullscreen terminal UI

**Status:** Accepted.

dshrs uses the terminal's alternate screen: transcript above, composer and status below, with modals borrowing focus instead of replacing or scrolling the shell transcript. Keep a bounded in-memory presentation cache. Treat app scrolling as a local viewport, not persisted session history. Restore the previous screen and terminal modes on normal exit and recoverable errors.

An inline viewport avoids owning the entire screen but constrains modal space and couples transcript browsing to the terminal.
