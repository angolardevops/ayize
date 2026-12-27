#!/usr/bin/env python3
"""A aceitação do `ayize build --native --target` (AEP-0034, Fase 2): gera código nativo, e corre-o no alvo.

Uso:
  native-check.py build <ayize> <alvo> <pasta>   em qualquer máquina, com as bibliotecas nativas do alvo instaladas
  native-check.py run <pasta> [prefixo…]         no alvo (o prefixo é, p. ex., um `docker run …`)

Os programas são os do teste do JIT marcados como compiláveis (`c("…")` em jit_equivalence.rs), que têm todos de
compilar, e os da conformance que cabem no subset compilável. O resultado esperado é o do interpretador: o
`.out` da conformance, ou o que o `ayize run` escreve nesta máquina. Cada programa é gerado duas vezes, e os
bytes têm de ser os mesmos.
"""
import json
import os
import pathlib
import re
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor

ROOT = pathlib.Path(__file__).resolve().parents[2]
SUITE = ROOT / "conformance"
CORPUS = ROOT / "crates/ayize-cli/tests/jit_equivalence.rs"
OUTSIDE = "outside the compiled subset"
# Fora do que o AOT aceita, embora o JIT os corra: o `main` devolve um valor que o executável não sabe mostrar.
MAIN_RETURN = "main returns"
# Um programa sem `main` (um script) não se compila para nativo.
SCRIPT = "parse error"


def corpus() -> tuple[list[tuple[str, str]], set[str]]:
    """Os programas escritos no próprio teste, e os nomes dos da conformance que ele também usa."""
    text = CORPUS.read_text(encoding="utf-8")
    text = text[text.index("const CORPUS") :]
    text = text[: text.index("\n];")]
    found = re.findall(r'^ +c\("((?:[^"\\]|\\.)*)"\),', text, re.M)
    from_suite = re.findall(r'^ +c\(include_str!\("[^"]*/conformance/([^"/]+)\.az"\)\),', text, re.M)
    expected = len(re.findall(r"^ +c\(", text, re.M))
    if not found or len(found) + len(from_suite) != expected:
        sys.exit(f"read {len(found) + len(from_suite)} of the {expected} programs in {CORPUS.name}")
    # Os escapes que lá se usam (`\n`, `\"`, `\\`) são também os do JSON.
    return [(f"jit-{i:03}", json.loads(f'"{source}"')) for i, source in enumerate(found)], {f"c-{n}" for n in from_suite}


def conformance() -> list[tuple[str, str, str]]:
    cases = [p for p in sorted(SUITE.glob("*.az")) if p.with_suffix(".out").exists()]
    return [(f"c-{p.stem}", p.read_text(encoding="utf-8"), p.with_suffix(".out").read_bytes().decode()) for p in cases]


def ayize_env() -> dict[str, str]:
    return {k: v for k, v in os.environ.items() if not k.startswith("AYIZE_") or k == "AYIZE_HOME"}


def build_env(target: str) -> dict[str, str]:
    """Para Linux não pode ser preciso nenhum linker: tira-se o `cc` do caminho."""
    env = ayize_env()
    if target.startswith("linux"):
        env |= {"PATH": "/nonexistent", "CC": "/nonexistent/cc"}
    return env


def build(ayize: str, target: str, out: pathlib.Path) -> None:
    ayize = str(pathlib.Path(ayize).resolve())
    out = out.resolve()
    out.mkdir(parents=True, exist_ok=True)

    def one(case: tuple[str, str, str | None]) -> tuple[str, list | None, str | None]:
        """(nome, [saída, correu bem], porque não se gerou)."""
        name, source, expected = case
        with tempfile.TemporaryDirectory() as tmp:
            program = pathlib.Path(tmp, f"{name}.az")
            program.write_text(source, encoding="utf-8", newline="\n")

            def compile_to(exe: pathlib.Path) -> subprocess.CompletedProcess:
                command = [ayize, "build", "--native", str(program), "--target", target, "-o", str(exe)]
                return subprocess.run(command, cwd=tmp, env=build_env(target), capture_output=True, text=True, encoding="utf-8")

            r = compile_to(out / name)
            if r.returncode != 0:
                return name, None, r.stderr.strip()
            again = pathlib.Path(tmp, "again")
            compile_to(again)
            if again.read_bytes() != (out / name).read_bytes():
                return name, None, "two builds gave different bytes"
            ok = True
            if expected is None:
                r = subprocess.run([ayize, "run", str(program)], cwd=tmp, env=ayize_env(), capture_output=True, timeout=60)
                expected, ok = r.stdout.decode(), r.returncode == 0
            return name, [expected, ok], None

    programs, must_build = corpus()
    cases = [(n, s, None) for n, s in programs] + conformance()
    scripts = {n for n, source, _ in cases if not re.search(r"^fn main\(", source, re.M)}
    with ThreadPoolExecutor(4) as pool:
        results = list(pool.map(one, cases))
    expected = {name: text for name, text, error in results if error is None}
    refused = [name for name, _, error in results if error and name.startswith("c-") and name not in must_build and (OUTSIDE in error or SCRIPT in error and name in scripts)]
    refused += [name for name, _, error in results if error and MAIN_RETURN in error]
    failures = [f"{name}: {error}" for name, _, error in results if error and name not in refused]
    (out / "expected.json").write_text(json.dumps(expected, indent=1, sort_keys=True), encoding="utf-8")
    print(f"{target}: built {len(expected)} programs, twice each; {len(refused)} are not for the native backend")
    if failures or not expected:
        sys.exit("\n".join(failures) or "nothing was built")


def run(folder: pathlib.Path, prefix: list[str]) -> None:
    expected = json.loads((folder / "expected.json").read_text(encoding="utf-8"))

    def one(name: str) -> str | None:
        exe = (folder / name).resolve()
        if not exe.exists():
            return f"{name}: missing"
        if not prefix:
            exe.chmod(0o755)  # o `upload-artifact` perde a permissão de execução
        try:
            r = subprocess.run([*prefix, str(exe)], capture_output=True, timeout=60, env=ayize_env())
        except subprocess.TimeoutExpired:
            return f"{name}: timed out"
        want, ok = expected[name]
        # Um programa que falha (um `main` que devolve `Err`) também tem de falhar como nativo.
        if r.stdout.decode(errors="replace") != want or (r.returncode == 0) != ok:
            return f"{name}: exit {r.returncode}\n--- expected (success: {ok})\n{want}--- got\n{r.stdout.decode(errors='replace')}--- stderr\n{r.stderr.decode(errors='replace')}"
        return None

    with ThreadPoolExecutor(4) as pool:
        failures = [f for f in pool.map(one, expected) if f]
    print(f"{len(expected)} runs, {len(failures)} failures")
    if failures or not expected:
        sys.exit("\n\n".join(failures) or "nothing ran")


def main() -> None:
    args = sys.argv[1:]
    if args[:1] == ["build"] and len(args) == 4:
        build(args[1], args[2], pathlib.Path(args[3]))
    elif args[:1] == ["run"] and len(args) >= 2:
        run(pathlib.Path(args[1]), args[2:])
    else:
        sys.exit(__doc__)


main()
