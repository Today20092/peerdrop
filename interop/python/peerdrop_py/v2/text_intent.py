"""The hint `x-text-intent` (§11.10): which button to offer beside a short text once it is saved.
Nothing here acts: only the person who presses the button does."""

import re

CODES = {"text", "clipboard", "url"}
UNKNOWN = "unknown"  # a later code, for which there is no button
MAX_BYTES, MAX_URL_BYTES = 65536, 2048
URL = re.compile(r"https://(?:[a-z][a-z0-9]{0,62}\.)+[a-z]{2,63}(?:/[A-Za-z0-9/_-]*)?")


def action(item: dict, saved: bytes) -> str | None:
    """The button for `item`, or None. `saved` are the checked bytes, never a new file at its path."""
    intent = item.get("x-text-intent")
    if intent not in CODES or item["kind"] != "file" or item.get("mime") != "text/plain":
        return None
    if item.get("size") != len(saved) or not 1 <= len(saved) <= MAX_BYTES or b"\0" in saved:
        return None
    try:
        text = saved.decode("utf-8")
    except UnicodeDecodeError:
        return None
    if intent == "url" and (len(saved) > MAX_URL_BYTES or not URL.fullmatch(text)):
        return None
    return intent
