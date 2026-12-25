# Close this chat

Once you have verified DONE or DROP, confirm the result to the user and
close your own thread automatically. The goal is to remove finished work
from the active list while preserving the conversation for later.

Before closing, check the entire thread for other assignments, outstanding
requests, active child work and failed cleanup. A verdict on one PR cannot
retire an unrelated task. If anything remains, report it and stay open.

Send the short confirmation **before** the closing call so the user can
read it even if the client hides the thread immediately. Include the proof,
what you closed or cleaned up and any deliberately preserved shared work.
Never claim the archive succeeded before the client confirms it.

Use the current client's native action as the last tool call.

- **Codex**. When available, use `set_thread_archived` with
  `{"archived":true}`. Omit `threadId` to target the calling task. This
  also archives descendants. Check that they belong to the finished work
  and have no outstanding duties. If you cannot establish that, stay open.
- **T3 Code**. Use `t3_thread_organize` with `settle`.
- **Other clients**. Use a supported equivalent for the calling thread.
  If unavailable or the action fails, report the reason the chat remains
  open. Preserve the outcome and avoid repeating completed cleanup.

Herdr can host the chat. A pane ID alone cannot identify a conversation.
Do not substitute a pane close, process kill or simulated keystrokes for
archiving a conversation. Never archive a different chat following the
same PR.
