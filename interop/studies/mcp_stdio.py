# /// script
# requires-python = ">=3.12"
# dependencies = [
#     "anyio==4.16.0",
#     "mcp==1.30.0",
# ]
# ///
"""mcp_stdio.py offers one generated loopback job over MCP standard streams.

uv run interop/studies/mcp_stdio.py

With no job, the server refuses transfers. See docs/bindings/mcp-stdio.md
for the SDK client and the opt-in send and fetch checks.
"""

import sys

if __name__ == "__main__" and {"-h", "--help"}.intersection(sys.argv[1:]):
    print(__doc__)
    raise SystemExit(0)

import asyncio
import io
import json
import logging
import mmap
import os
from pathlib import Path
import re

from anyio import wrap_file
from mcp import types
from mcp.server.lowlevel import Server
from mcp.server.stdio import stdio_server

TOOLS = {
    "send": "Send the generated sample once if this is the selected job.",
    "fetch": "Fetch the generated sample once if this is the selected job.",
    "check": "Check the selected delivery without sending files.",
    "list": "Show the selected job's local record status.",
}
ROUTE = ["--local", "--route-policy", "local_only"]
SAMPLE = bytes(range(256)) * 16


def loopback(cli: Path, folder: Path):
    # Release builds ignore the test network file. Catch a mistaken binary before starting it.
    if cli.name not in ("peerdrop.exe", "peerdrop") or not cli.is_absolute():
        raise ValueError
    with cli.open("rb") as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as binary:
        if binary.find(b"PEERDROP_TEST_NETWORKS") < 0:
            raise ValueError
    folder.mkdir(mode=0o700)
    (folder / "networks").write_text("127.0.0.1/32\n", encoding="ascii")
    env = {k: os.environ[k] for k in ("SystemRoot", "WINDIR") if k in os.environ}
    return dict(env, PEERDROP_TEST_NETWORKS="networks")


async def run(cli, folder, env, args):
    async with asyncio.timeout(25):
        child = await asyncio.create_subprocess_exec(
            cli,
            "--home",
            folder / "home",
            *args,
            cwd=folder,
            env=env,
            stdin=asyncio.subprocess.DEVNULL,
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.DEVNULL,
            limit=16384,
        )
        try:
            assert child.stdout
            row = json.loads(await child.stdout.readline(), object_pairs_hook=unique)
            if await child.stdout.read(1):
                raise ValueError
            code = await child.wait()
            if type(row["v"]) is not int or row["v"] != 1 or row["ok"] is not (code == 0):
                raise ValueError
            return code, row
        finally:
            if child.returncode is None:
                child.kill()
                await child.communicate()


def outcome(op, job, code, row):
    if code or row.get("reason") or row.get("truncated"):
        return "unavailable" if op == "list" else "unconfirmed"
    if op == "list":
        if row.get("unreadable"):
            return "unavailable"
        if row["transfers"] == []:
            return "empty"
        (record,) = row["transfers"]
        if record["id"] != job or record["route"] != "local_only" or record["local"] is not True:
            return "unavailable"
        return "arrived" if record["outcome"] == "arrived" else "unconfirmed"
    if row.get("id") != job or row.get("state") != "arrived":
        return "unconfirmed"
    if "items" not in row:
        return "arrived"
    items = row["items"]
    if type(items["total"]) is int and items["total"] == 1 and not items.get("not_arrived"):
        for status in ("saved", "received"):
            if items["counts"] == {status: 1} and type(items["counts"][status]) is int:
                return status
    return "unconfirmed"


class Job:
    def __init__(self, program, root, mode, job):
        if mode not in ("send", "fetch") or not re.fullmatch("[a-z][a-z0-9-]{0,47}", job):
            raise ValueError
        self.cli = Path(program)
        self.folder = Path(root) / "client"
        link = Path(root) / "invite"
        if not link.is_absolute() or link.is_symlink() or not link.is_file() or link.stat().st_size > 65536:
            raise ValueError
        self.env = loopback(self.cli, self.folder)
        self.id = job
        self.busy = False
        self.commands = {"list": ["list", "--limit", "1"], "check": ["check", "--", job]}
        args = [mode, *ROUTE, "--no-labels", "--attempts", "1", "--timeout", "20s", "--id", job]
        if mode == "send":
            source = self.folder / "sample"
            source.write_bytes(SAMPLE)
            args.extend(["--protocol", "2", "--to", link, "--", source])
        else:
            args.extend(["--from", link, "--into", self.folder / "out"])
        self.commands[mode] = args

    async def call(self, op):
        if self.busy or op not in self.commands:
            return "refused"
        self.busy = True
        try:
            # Consume permission before spawning, even on cancellation or lost output.
            args = self.commands.pop(op) if op in ("send", "fetch") else self.commands[op]
            code, row = await run(self.cli, self.folder, self.env, args)
            return outcome(op, self.id, code, row)
        except Exception:
            return "unavailable" if op == "list" else "unconfirmed"
        finally:
            self.busy = False


class Frames(io.TextIOWrapper):
    remaining = 32

    def readline(self, size=-1):
        if not self.remaining:
            return ""
        self.remaining -= 1
        line = super().readline(8193)
        if not line.endswith("\n") or len(line) > 8192:
            return ""
        # JSON-RPC echoes ids. Only allow small integers on this test pipe.
        msg = json.loads(line, object_pairs_hook=unique)
        if "id" in msg and (type(msg["id"]) is not int or not 0 <= msg["id"] < 2**31):
            return ""
        if msg.get("method") == "tools/call":
            params = msg["params"]
            if params.keys() - {"name", "arguments", "_meta"} or params.get("arguments", {}) != {}:
                msg["params"] = {"name": "refused"}
                return json.dumps(msg) + "\n"
        return line


def unique(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError
    return obj


async def serve(job):
    server = Server("peerdrop-study")

    @server.list_tools()
    async def tools():
        schema = {"type": "object", "properties": {}, "additionalProperties": False}
        return [types.Tool(name=k, description=v, inputSchema=schema) for k, v in TOOLS.items()]

    # SDK validation messages can quote rejected arguments.
    @server.call_tool(validate_input=False)
    async def call(name, arguments):
        status = "refused" if arguments or job is None else await job.call(name)
        return types.CallToolResult(
            content=[types.TextContent(type="text", text=status)],
            isError=status in ("refused", "unavailable", "unconfirmed"),
        )

    stdin = wrap_file(Frames(sys.stdin.buffer, encoding="utf-8"))
    async with stdio_server(stdin=stdin) as (reader, writer):
        await server.run(reader, writer, server.create_initialization_options())


if __name__ == "__main__":
    logging.disable()
    try:
        asyncio.run(serve(Job(*sys.argv[1:]) if len(sys.argv) > 1 else None))
    except Exception:
        sys.exit(2)
