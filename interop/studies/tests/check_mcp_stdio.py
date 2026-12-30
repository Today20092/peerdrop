"""Use the study's uv environment. Only --loopback PATH runs a PeerDrop process."""

import asyncio
import io
import json
from pathlib import Path
import re
import sys
from tempfile import TemporaryDirectory
from unittest.mock import AsyncMock, patch

from mcp import ClientSession, StdioServerParameters, types
from mcp.client.stdio import stdio_client

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import mcp_stdio as study  # noqa: E402


async def client(*args):
    params = StdioServerParameters(command=sys.executable, args=["-I", study.__file__, *map(str, args)])
    async with stdio_client(params) as streams, ClientSession(*streams) as session:
        hello = await session.initialize()
        assert hello.capabilities.tools
        tools = (await session.list_tools()).tools
        assert {t.name for t in tools} == {"send", "fetch", "check", "list"}
        for tool in tools:
            assert tool.inputSchema == {"type": "object", "properties": {}, "additionalProperties": False}

        async def expect(name, status, arguments=None):
            result = await session.call_tool(name, arguments or {})
            assert result.content == [types.TextContent(type="text", text=status)]
            assert result.isError == (status == "refused")

        for key in ("path", "link", "token", "command", "host", "job", "args"):
            await expect("send", "refused", {key: "private-input"})
        await expect("private-input", "refused")
        if args:
            mode = args[2]
            await expect("list", "empty")
            await expect("send" if mode == "fetch" else "fetch", "refused")
            await expect(mode, "saved")
            await expect(mode, "refused")
            await expect("check", "arrived")
            await expect("list", "arrived")
        else:
            await expect("send", "refused")


async def fixtures(root):
    (root / "invite").touch()
    cli = root / "peerdrop.exe"
    cli.write_bytes(b"release")
    try:
        study.Job(cli, root, "send", "job")
    except ValueError:
        pass
    else:
        raise AssertionError
    cli.write_bytes(b"PEERDROP_TEST_NETWORKS")
    job = study.Job(cli, root, "send", "job")
    with patch.object(study, "run", side_effect=TimeoutError) as run:
        assert await job.call("fetch") == "refused"
        assert await job.call("send") == "unconfirmed"
        assert await job.call("send") == "refused"
        run.assert_awaited_once()
        _, cwd, env, args = run.call_args.args
        assert set(env) <= {"SystemRoot", "WINDIR", "PEERDROP_TEST_NETWORKS"}
        assert (cwd / env["PEERDROP_TEST_NETWORKS"]).read_text().strip() == "127.0.0.1/32"
        assert args[1:4] == ["--local", "--route-policy", "local_only"]
        assert args[args.index("--attempts") + 1] == "1" and args[-1].read_bytes() == study.SAMPLE
    row = {"id": "job", "state": "arrived", "message": "private-output"}
    assert study.outcome("check", "job", 0, row) == "arrived"
    listed = {"transfers": [dict(id="job", local=True, route="local_only", outcome="arrived", paths=["private"])]}
    assert study.outcome("list", "job", 0, listed) == "arrived"
    assert study.outcome("list", "job", 0, dict(listed, truncated=True)) == "unavailable"
    for value, status in [(1, "saved"), (True, "unconfirmed"), (2, "unconfirmed")]:
        row["items"] = {"total": 1, "counts": {"saved": value}}
        assert study.outcome("send", "job", 0, row) == status
        assert study.outcome("fetch", "job", 4, row) == "unconfirmed"
        assert study.outcome("send", "other", 0, row) == "unconfirmed"
    row.update(v=1, ok=True, items={"total": 1, "counts": {"received": 1}})
    for data, expected in [
        (json.dumps(row), "received"),
        (json.dumps(dict(row, ok=False)), "unconfirmed"),
        (json.dumps(row) + "\n{}", "unconfirmed"),
        ("private-output", "unconfirmed"),
    ]:
        stream = asyncio.StreamReader()
        stream.feed_data(data.encode() + b"\n")
        stream.feed_eof()
        child = AsyncMock(stdout=stream, returncode=0)
        child.wait.return_value = 0
        with patch.object(asyncio, "create_subprocess_exec", return_value=child):
            assert await job.call("check") == expected
    for line in (b'{"id":"private-input"}\n', b"x" * 8192 + b"\n"):
        assert not study.Frames(io.BytesIO(line)).readline()


async def exchange(cli, root, mode):
    peer = root / "peer"
    env = study.loopback(cli, peer)
    server = await asyncio.create_subprocess_exec(
        cli,
        "--home",
        peer / "home",
        "serve",
        *study.ROUTE,
        "--port",
        "0",
        "--once",
        "--timeout",
        "45s",
        "--max-bytes",
        "4096",
        cwd=peer,
        env=env,
        stdin=asyncio.subprocess.DEVNULL,
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.DEVNULL,
    )
    try:
        assert server.stdout
        ready = json.loads(await server.stdout.readline())
        assert ready["event"] == "ready" and ready["tokens"] == 0
        # Check the public ready hint before creating an invitation. Never open the grant file.
        assert re.fullmatch(r"peerdrop://v2/[a-f0-9]{64}\?m=push&a=127\.0\.0\.1:\d+", ready["link"])
        if mode == "send":
            grant, out = ["--into", peer / "out"], peer / "out"
        else:
            (peer / "sample").write_bytes(study.SAMPLE)
            grant, out = ["--share", peer / "sample"], root / "client" / "out"
        code, token = await study.run(
            cli,
            peer,
            env,
            [
                "token",
                "create",
                *grant,
                "--link-file",
                root / "invite",
                "--uses",
                "1",
                "--max-total-bytes",
                "4096",
                "--expires",
                "1m",
            ],
        )
        assert not code and not token.get("warnings")
        await client(cli, root, mode, "job")
        assert await server.wait() == 0 and (out / "sample").read_bytes() == study.SAMPLE
    finally:
        if server.returncode is None:
            server.kill()
            await server.communicate()


async def main():
    if not __debug__:
        raise SystemExit(2)
    if len(sys.argv) == 1:
        with TemporaryDirectory() as folder:
            await fixtures(Path(folder))
            await asyncio.wait_for(client(), 30)
        print("MCP initialized, four closed schemas and refusals verified")
    elif len(sys.argv) == 3 and sys.argv[1] == "--loopback":
        for mode in ("send", "fetch"):
            with TemporaryDirectory() as folder:
                await asyncio.wait_for(exchange(Path(sys.argv[2]), Path(folder), mode), 60)
            print(mode, "saved, checked, listed and bytes matched")
    else:
        raise SystemExit(2)


if __name__ == "__main__":
    asyncio.run(main())
