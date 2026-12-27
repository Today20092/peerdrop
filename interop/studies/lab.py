"""Fixtures for isolated Linux processes. No shell, host state or external addresses."""

from contextlib import contextmanager
from hashlib import file_digest
from pathlib import Path
import json
import os
import sys
import ssl
import subprocess


def show_help(description, arguments=""):
    """Explain the runner before importing optional or Linux-only dependencies."""
    if {"-h", "--help"}.isdisjoint(sys.argv[1:]):
        return
    study = Path(sys.argv[0])
    print(f"{study.name}  {description}\n\nRun from the repository root on Linux.")
    print(f"    sh interop/studies/isolated.sh {study.stem} {arguments}".rstrip())
    sys.exit(0)


def failed(error_type, error, trace):
    # Never print URLs, tickets, foreign app output, or exception text.
    while trace.tb_next:
        trace = trace.tb_next
    print("fixture failed", error_type.__name__, "line", trace.tb_lineno, file=sys.stderr)


def check_binary(path, expected):
    with open(path, "rb") as binary:
        if file_digest(binary, "sha256").hexdigest() != expected:
            raise RuntimeError("unexpected release binary")


def check_lab(app=None, *, bridge=False):
    sys.excepthook = failed
    if not __debug__ or Path.cwd() != Path("/tmp/lab") or Path.home() != Path.cwd():
        raise RuntimeError("use isolated.sh")
    if [row.split(":")[0].strip() for row in Path("/proc/net/dev").read_text().splitlines()[2:]] != ["lo"]:
        raise RuntimeError("requires loopback only")
    if app or bridge:
        pins = json.loads(Path("/targets.json").read_bytes())
        check_binary("/app", pins["targets"][app]["lab"]["binary_sha256"])
        if bridge:
            check_binary("/peerdrop", pins["native"]["binary_sha256"])


@contextmanager
def child(*args, program="/app", **kwargs):
    with subprocess.Popen([program, *args], **kwargs) as process:
        try:
            yield process
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    process.kill()


def certificate(directory, algorithm):
    """Create a new self-signed test identity, returned as a path and public DER."""
    directory.mkdir(mode=0o700, parents=True)
    identity = directory / "identity.pem"
    public = directory / "public.pem"
    subprocess.run(
        [
            "openssl",
            "req",
            "-x509",
            "-nodes",
            "-days",
            "1",
            "-newkey",
            algorithm,
            *(["-pkeyopt", "ec_paramgen_curve:P-256"] if algorithm == "ec" else []),
            "-subj",
            "/CN=lab",
            "-addext",
            "subjectAltName=IP:127.0.0.1",
            "-addext",
            "basicConstraints=critical,CA:FALSE",
            "-keyout",
            identity,
            "-out",
            public,
        ],
        check=True,
        capture_output=True,
        timeout=5,
    )
    os.chmod(identity, 0o600)
    with identity.open("ab") as dest:
        dest.write(public.read_bytes())
    return identity, ssl.PEM_cert_to_DER_cert(public.read_text())


def context(server, identity, peer):
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER if server else ssl.PROTOCOL_TLS_CLIENT)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    ctx.load_cert_chain(identity)
    ctx.verify_mode = ssl.CERT_REQUIRED
    ctx.load_verify_locations(cadata=peer)
    return ctx
