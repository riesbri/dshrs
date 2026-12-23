# 0012: No transcript export yet

**Status:** Accepted.

dshrs has no export. It hides and refuses `/export`, which belongs to Harness, so that it is not sent to the model as a prompt. Mouse selection is the way to copy text.

Harness's own export is a plugin of its web app: the SDK profile does not load it, it downloads through a browser, and its archive holds the complete raw logs. dshrs, for its part, has no authority to write files for the user, and going through the model's `write` tool would need a turn or bypass tool policy.

Reconsider this when Harness can export to a path, or when a new record authorizes a narrow export in the frontend. It must then run only on an explicit action, show its scope and destination first, leave out reasoning and hidden data, mark what was cut, and never overwrite a file silently.
