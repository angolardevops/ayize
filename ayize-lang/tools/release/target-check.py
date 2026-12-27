#!/usr/bin/env python3
"""A aceitação do `ayize build --target` (AEP-0034): gera a conformance como executáveis, e corre-os no alvo.

Uso:
  target-check.py build <ayize> <alvo> <pasta> [--all]   em qualquer máquina, com o runtime do alvo já instalado
  target-check.py run <alvo> <pasta> [--all] [prefixo…]  no alvo (o prefixo é, p. ex., um `docker run …`, ou
                                                         `wasmtime run --dir=/tmp`)

O `build` guarda em <pasta> o SHA-256 de cada executável (`hashes.json`) e alguns executáveis inteiros. Os
hashes têm de ser iguais em todas as máquinas: assim, correr os que foram gerados numa delas prova os de
todas, sem transportar 1 GB. Com `--all`, o `build` guarda os executáveis todos, e o `run` exige-os
todos: um que falte é uma falha, e não um programa a menos.
"""
import hashlib
import json
import os
import pathlib
import re
import shutil
import signal
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor

SUITE = pathlib.Path(__file__).resolve().parents[2] / "conformance"
CONCURRENT = ("spawn", "http.serve")
# O que só existe em Unix: em Windows, estes casos geram-se mas não se correm (e o `run` diz quantos foram).
UNIX_ONLY = ("context.with_signal", "e2e.shell", "cpu_seconds")
# Alguns programas chegam a cada alvo vindos de cada máquina, e correm.
SAMPLE = 3
# Um sinal entregue a sério, que a conformance não pode ter: precisa de alguém de fora que o envie.
SIGNAL = "signal-int"
SIGNAL_SOURCE = """import os
fn main() {
    let signals = os.signal("INT")
    print("ready")
    let v = <- signals
    print("got", v)
}
"""

# O que não existe em WebAssembly. Um caso que use isto tem de recusar, com o erro que diz porquê; todos os
# outros têm de dar a saída da conformance.
WASM_MISSING = re.compile(r"\bspawn\b|\bparallel\.go\(|\btask\.scope\(|\btime\.(after|tick)\(|\bnet\.listen\(|\bhttp\.serve\(")
WASM_REFUSAL = "is not available on wasm32-wasip1"
# Só em WebAssembly: (código, saída, código de saída, texto no stderr).
WASM_CASES = {
    "wasm-callbacks": (
        "fn f(n) { if n == 0 { return 0 }  return 1 + [n - 1].map(fn(k) => f(k))[0] }\n"
        "fn main() { print(f(100))\n print(f(5000)) }\n",
        "100\n", 1, "[E0522] recursion limit exceeded (128 callbacks",
    ),
    "wasm-recursion": (
        "fn f(n) { if n == 0 { return 0 }  return 1 + f(n - 1) }\nfn main() { print(f(9000))\n print(f(20000)) }\n",
        "9000\n", 1, "[E0522] recursion limit exceeded (10000)",
    ),
    # Um programa maior do que uma página de memória, a alocar muito: o alocador não pode tocar no programa.
    "wasm-large": (
        "".join(f'fn f{i}() {{ return "{i:0100}" }}\n' for i in range(3000))
        + "fn main() {\n let mut xs = []\n for i in 0..200000 { xs.push(\"linha ${i}\") }\n"
        " print(xs.len(), xs[199999], f0() == f2999(), f2999().len())\n}\n",
        "200000 linha 199999 false 100\n", 0, "",
    ),
    "wasm-process": (
        'import os\nfn main() { print(os.exec("ls", []).is_err())\n os.exit(3) }\n', "true\n", 3, "",
    ),
    # Sem threads, em sequência: o resultado é o mesmo.
    "wasm-parallel-map": (
        "import parallel\nfn main() { print(parallel.map([3, 1, 2], fn(x) => x * x)) }\n", "[9, 1, 4]\n", 0, "",
    ),
}


def expected_output(path: pathlib.Path) -> bytes:
    """O `.out` do caso. Só muda a dica do FFI: num executável já construído, a lista não se altera ao correr."""
    text = path.with_suffix(".out").read_bytes().decode()  # há casos com `\r\n`
    text = text.replace("To allow it, add to Ayize.toml:", "The list is fixed when the executable is built. "
                        "To allow it, add to Ayize.toml and build again:")
    return re.sub(r"\n +or run with --allow-ffi=.*", "", text).encode()


def cases() -> list[tuple[str, str, pathlib.Path]]:
    """(nome, edição, ficheiro) de cada programa: os da primeira edição na raiz, os das outras em pastas."""
    found = []
    for path in sorted(SUITE.rglob("*.az")):
        parent = path.parent.relative_to(SUITE).as_posix()
        if path.with_suffix(".out").exists() and (parent == "." or parent.isdigit()):
            edition = "2026" if parent == "." else parent
            found.append((f"c{edition}-{path.stem}", edition, path))
    if not found:
        sys.exit(f"no conformance cases in {SUITE}")
    return found


def local_modules() -> list[str]:
    """Os módulos de utilizador da suite, em `conformance/ayize_modules/`."""
    return sorted(p.name for p in (SUITE / "ayize_modules").iterdir() if (p / "src" / f"{p.name}.az").exists())


def extras(target: str) -> dict[str, str]:
    """Os programas que não são da conformance: nome → código."""
    return {n: c[0] for n, c in WASM_CASES.items()} if target == "wasm" else {SIGNAL: SIGNAL_SOURCE}


def build(ayize: str, target: str, out: pathlib.Path, keep_all: bool) -> None:
    ayize = str(pathlib.Path(ayize).resolve())
    out.mkdir(parents=True, exist_ok=True)
    hashes = {}
    programs = [(name, edition, path.read_bytes()) for name, edition, path in cases()]
    programs += [(name, "2026", source.encode()) for name, source in extras(target).items()]
    for i, (name, edition, source) in enumerate(programs):
        with tempfile.TemporaryDirectory() as tmp:
            project = pathlib.Path(tmp)
            (project / "src").mkdir()
            (project / "src/main.az").write_bytes(source)
            manifest = f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "{edition}"\nentry = "src/main.az"\n'
            # Os módulos de utilizador da suite (`conformance/ayize_modules/<nome>`) que o programa importa vão
            # com ele, como dependências de caminho.
            deps = [m for m in local_modules() if re.search(rb"^import %s\b" % m.encode(), source, re.M)]
            if deps:
                manifest += "\n[dependencies]\n"
            for m in deps:
                shutil.copytree(SUITE / "ayize_modules" / m, project / m)
                (project / m / "Ayize.toml").write_text(
                    f'[package]\nname = "{m}"\nversion = "0.1.0"\nlib = "src/{m}.az"\n', encoding="utf-8"
                )
                manifest += f'{m} = {{ path = "{m}" }}\n'
            (project / "Ayize.toml").write_text(manifest, encoding="utf-8", newline="\n")
            r = subprocess.run([ayize, "build", "--target", target], cwd=project, capture_output=True, text=True)
            if r.returncode != 0:
                sys.exit(f"{name}: build failed\n{r.stdout}{r.stderr}")
            (exe,) = [p for p in (project / "build" / target).iterdir()]
            hashes[exe.name] = hashlib.sha256(exe.read_bytes()).hexdigest()
            if keep_all or i < SAMPLE or name in extras(target):
                shutil.move(exe, out / exe.name)
    (out / "hashes.json").write_text(json.dumps(hashes, indent=1, sort_keys=True), encoding="utf-8")
    print(f"built {len(hashes)} programs for {target}")


def check_signal(exe: pathlib.Path) -> str | None:
    """O programa recebe o Ctrl-C e acaba por si. Em Windows envia-se o Ctrl-Break, o único que se pode dirigir
    a um processo; o Ayize trata os dois como `INT`."""
    windows = os.name == "nt"
    flags = subprocess.CREATE_NEW_PROCESS_GROUP if windows else 0
    p = subprocess.Popen([str(exe)], stdout=subprocess.PIPE, text=True, creationflags=flags)
    try:
        first = p.stdout.readline().strip()
        p.send_signal(signal.CTRL_BREAK_EVENT if windows else signal.SIGINT)
        rest = p.communicate(timeout=30)[0].strip()
    except subprocess.TimeoutExpired:
        p.kill()
        return f"{SIGNAL}: the signal did not arrive"
    if (first, rest, p.returncode) != ("ready", "got INT", 0):
        return f"{SIGNAL}: got {first!r}, {rest!r}, exit {p.returncode}"
    return None


def run(target: str, folder: pathlib.Path, need_all: bool, prefix: list[str]) -> None:
    pathlib.Path("/tmp").mkdir(exist_ok=True)  # os casos escrevem em /tmp; em Windows é C:\tmp
    hashes = json.loads((folder / "hashes.json").read_text(encoding="utf-8"))

    wasm = target == "wasm"
    suffix = ".exe" if target.startswith("windows") else ".wasm" if wasm else ""
    names = [name for name, _, _ in cases()]
    expected_files = {f"{n}{suffix}" for n in [*(names if need_all else names[:SAMPLE]), *extras(target)]}
    if set(hashes) != {f"{n}{suffix}" for n in [*names, *extras(target)]}:
        sys.exit("hashes.json does not list the whole conformance suite")
    if missing := sorted(f for f in expected_files if not (folder / f).exists()):
        sys.exit(f"missing programs: {', '.join(missing)}")

    skipped: list[str] = []

    def run_wasm(name: str, want: tuple[str, int, str]) -> str | None:
        """Corre um módulo; `want` é a saída, o código de saída e um texto do stderr."""
        out, code, err = want
        try:
            r = subprocess.run([*prefix, str((folder / f"{name}.wasm").resolve())], capture_output=True, timeout=120)
        except subprocess.TimeoutExpired:
            return f"{name}: timed out"
        stdout, stderr = r.stdout.decode(errors="replace"), r.stderr.decode(errors="replace")
        # Um programa recusado pode já ter escrito alguma coisa: aí só interessa o erro.
        if (stdout == out or err == WASM_REFUSAL) and r.returncode == code and err in stderr:
            return None
        return f"{name}: exit {r.returncode}, expected {code}\n--- expected\n{out}--- got\n{stdout}--- stderr\n{stderr}"

    def run_case(case: tuple[str, str, pathlib.Path]) -> list[str | None]:
        """Um resultado por corrida: `None` se passou, ou a falha."""
        name, _, path = case
        exe = (folder / f"{name}{suffix}").resolve()
        if not exe.exists():
            return []
        if hashlib.sha256(exe.read_bytes()).hexdigest() != hashes[exe.name]:
            return [f"{name}: the file does not match hashes.json"]
        expected = expected_output(path)
        source = path.read_text(encoding="utf-8")
        if target.startswith("windows") and any(call in source for call in UNIX_ONLY):
            skipped.append(name)
            return []
        if wasm:
            if WASM_MISSING.search(re.sub(r"//.*", "", source)):
                skipped.append(name)
                return [run_wasm(name, ("", 1, WASM_REFUSAL))]
            return [run_wasm(name, (expected.decode(), 0, ""))]
        results: list[str | None] = []
        for sched in ("green", "threads") if any(w in source for w in CONCURRENT) else ("green",):  # `green` é o de omissão
            env = {k: v for k, v in os.environ.items() if not k.startswith("AYIZE_")}
            try:
                r = subprocess.run([*prefix, str(exe)], capture_output=True, timeout=120, env={**env, "AYIZE_SCHED": sched})
            except subprocess.TimeoutExpired:
                results.append(f"{name} [{sched}]: timed out")
                continue
            ok = r.returncode == 0 and r.stdout == expected
            results.append(None if ok else
                f"{name} [{sched}]: exit {r.returncode}\n--- expected\n{expected.decode()}--- got\n"
                f"{r.stdout.decode(errors='replace')}--- stderr\n{r.stderr.decode(errors='replace')}"
            )
        return results

    # O `upload-artifact` perde a permissão de execução.
    for name in hashes:
        if (folder / name).exists():
            (folder / name).chmod(0o755)
    with ThreadPoolExecutor(4) as pool:
        results = [r for rs in pool.map(run_case, cases()) for r in rs]
    if wasm:
        results += [run_wasm(name, case[1:]) for name, case in WASM_CASES.items()]
    elif not prefix:  # através de um `docker run`, o sinal não chega ao programa da mesma maneira
        results.append(check_signal((folder / f"{SIGNAL}{suffix}").resolve()))
    failures, ran = [r for r in results if r], len(results)
    print(f"{ran} runs, {len(failures)} failures")
    if skipped:
        why = f"refused with the right error, {len(skipped)}" if wasm else "skipped, Unix only"
        print(f"{why}: {', '.join(sorted(skipped))}")
    if failures or ran == 0:
        sys.exit("\n\n".join(failures) or "nothing ran")


def main() -> None:
    args = sys.argv[1:]
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8")
        sys.stderr.reconfigure(encoding="utf-8")
    if args[:1] == ["build"] and len(args) in (4, 5):
        build(args[1], args[2], pathlib.Path(args[3]), args[4:] == ["--all"])
    elif args[:1] == ["run"] and len(args) >= 3:
        need_all = args[3:4] == ["--all"]
        run(args[1], pathlib.Path(args[2]), need_all, args[4 if need_all else 3:])
    else:
        sys.exit(__doc__)


main()
