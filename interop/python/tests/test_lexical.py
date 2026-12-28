"""Run the small §3.2 readers against the same payload bytes, including invalid UTF-8."""

import base64
import shutil
import subprocess

import pytest
from test_v2_contract import CONTROL, PROJECT, Malformed, frame, parse


def examples():
    for group in ("valid", "raw"):
        for case in CONTROL[group]:
            yield case["name"], frame(case), group == "valid"
    yield "escaped duplicate", rb'{"a":[{"x":0,"\u0078":1}]}', False
    yield "nested keys", rb'{"x":{"x":0},"y":[{"x":1},{"x":2}]}', True
    yield "64 levels", b'{"x":' + b"[" * 63 + b"0" + b"]" * 63 + b"}", True
    yield "escaped backslash", rb'{"text":"\\ud800 \"field\":5e-1{}"}', True
    yield "paired escapes", rb'{"text":"\ud83d\ude80"}', True
    yield "low surrogate", rb'{"text":"\udfff"}', False
    yield "lone high escape", rb'{"text":"\ud800\\udc00"}', False
    yield "trailing comma", b'{"a":[1,]}', False
    yield "largest integer", b'{"n":9007199254740991}', True
    yield "integer overflow", b'{"n":9007199254740992}', False


def test_python():
    for name, data, expected in examples():
        try:
            parse(data)
        except Malformed:
            assert not expected, name
        else:
            assert expected, name


@pytest.mark.parametrize(
    "command",
    ["node frame.mjs", "bun frame.mjs", "go run frame.go", "dart frame.dart", "swift frame.swift"],
    ids=["node", "bun", "go", "dart", "swift"],
)
def test_reader(command):
    runtime, *args = command.split()
    exe = shutil.which(runtime)
    if not exe:
        pytest.skip(f"{runtime} is not installed")
    cases = list(examples())
    lines = b"".join(base64.b64encode(data) + b"\n" for _, data, _ in cases)
    # The first `go run` also compiles its standard library, which took over 120 s on a CI runner.
    result = subprocess.run(
        [exe, *args], cwd=PROJECT.parent / "lexical", input=lines, stdout=subprocess.PIPE, check=True, timeout=400
    )
    for (name, _, expected), answer in zip(cases, result.stdout.splitlines(), strict=True):
        assert answer == (b"valid" if expected else b"malformed"), name
