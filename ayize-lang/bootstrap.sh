#!/usr/bin/env bash
# bootstrap.sh — Ayize local development environment setup
#
# Sets up everything needed to build, test and contribute to ayize-lang,
# including optional GPU (CUDA/wgpu), LLVM JIT, MPI, VLLM, and the
# VSCode/Antigravity IDE extension.
#
# Usage:
#   ./bootstrap.sh                  # base setup (Rust + build tools)
#   ./bootstrap.sh --llvm           # + LLVM 18 (JIT backend)
#   ./bootstrap.sh --gpu-wgpu       # + Vulkan (portable GPU)
#   ./bootstrap.sh --gpu-cuda       # + CUDA 12.x (NVIDIA GPU)
#   ./bootstrap.sh --mpi            # + OpenMPI (distributed training)
#   ./bootstrap.sh --vllm           # + Python vLLM (production serving)
#   ./bootstrap.sh --vsix           # + Node.js + vsce (extension build)
#   ./bootstrap.sh --all            # everything above
#   ./bootstrap.sh --verify         # check already-installed components

set -euo pipefail

# ─── Colours ──────────────────────────────────────────────────────────────────
RED='\033[0;31m'; GREEN='\033[0;32m'; YELLOW='\033[1;33m'
BLUE='\033[0;34m'; CYAN='\033[0;36m'; BOLD='\033[1m'; NC='\033[0m'

log()  { echo -e "${CYAN}▶${NC} $*"; }
ok()   { echo -e "${GREEN}✓${NC} $*"; }
warn() { echo -e "${YELLOW}⚠${NC} $*"; }
err()  { echo -e "${RED}✗${NC} $*" >&2; }
hdr()  { echo -e "\n${BOLD}${BLUE}══ $* ══${NC}"; }

# ─── Parse flags ──────────────────────────────────────────────────────────────
OPT_LLVM=false
OPT_GPU_WGPU=false
OPT_GPU_CUDA=false
OPT_MPI=false
OPT_VLLM=false
OPT_VSIX=false
OPT_VERIFY=false

for arg in "$@"; do
  case "$arg" in
    --llvm)      OPT_LLVM=true ;;
    --gpu-wgpu)  OPT_GPU_WGPU=true ;;
    --gpu-cuda)  OPT_GPU_CUDA=true ;;
    --mpi)       OPT_MPI=true ;;
    --vllm)      OPT_VLLM=true ;;
    --vsix)      OPT_VSIX=true ;;
    --all)       OPT_LLVM=true; OPT_GPU_WGPU=true; OPT_MPI=true; OPT_VLLM=true; OPT_VSIX=true ;;
    --verify)    OPT_VERIFY=true ;;
    --help|-h)
      grep '^# Usage:' -A 10 "$0" | grep -v '^#' && echo
      grep '^#   \./bootstrap' "$0" | sed 's/^#//'
      exit 0 ;;
    *)
      err "Unknown flag: $arg  (use --help)"
      exit 1 ;;
  esac
done

# ─── OS detection ─────────────────────────────────────────────────────────────
DISTRO=""
if [ -f /etc/os-release ]; then
  # shellcheck disable=SC1091
  . /etc/os-release
  DISTRO="${ID:-unknown}"
fi

apt_install() {
  if command -v apt-get &>/dev/null; then
    sudo apt-get install -y "$@"
  elif command -v dnf &>/dev/null; then
    sudo dnf install -y "$@"
  elif command -v brew &>/dev/null; then
    brew install "$@"
  else
    warn "Cannot install $* — no supported package manager found. Install manually."
  fi
}

# ─── Verify mode ──────────────────────────────────────────────────────────────
if $OPT_VERIFY; then
  hdr "Verify installed components"

  check() {
    local name=$1; shift
    if "$@" &>/dev/null; then ok "$name: $("$1" --version 2>&1 | head -1)"
    else warn "$name: NOT found"; fi
  }

  check "Rust/cargo"    cargo --version
  check "rustfmt"       rustfmt --version
  check "clippy"        cargo clippy --version
  check "git"           git --version
  check "ayize"         ayize --version
  command -v llvm-18-config &>/dev/null && \
    ok "LLVM 18: $(llvm-18-config --version)" || warn "LLVM 18: not found"
  command -v nvcc &>/dev/null && \
    ok "CUDA: $(nvcc --version | grep release | head -1)" || warn "CUDA: not found"
  command -v mpirun &>/dev/null && \
    ok "MPI: $(mpirun --version 2>&1 | head -1)" || warn "MPI: not found"
  command -v python3 &>/dev/null && \
    { python3 -c "import vllm; print(vllm.__version__)" 2>/dev/null && ok "vLLM: installed" \
      || warn "vLLM: Python installed but vllm not"; } || warn "Python3: not found"
  command -v node &>/dev/null && \
    ok "Node.js: $(node --version)" || warn "Node.js: not found"
  command -v vsce &>/dev/null && \
    ok "vsce: $(vsce --version)" || warn "vsce: not found"

  echo
  exit 0
fi

# ═══════════════════════════════════════════════════════════════════════════════
hdr "Ayize Bootstrap — $(date '+%Y-%m-%d %H:%M:%S')"
# ═══════════════════════════════════════════════════════════════════════════════

# ─── 1. System build tools ────────────────────────────────────────────────────
hdr "1/7  System build tools"
log "Installing build-essential, pkg-config, git, curl, ca-certificates..."
if command -v apt-get &>/dev/null; then
  sudo apt-get update -qq
  sudo apt-get install -y \
    build-essential pkg-config git curl ca-certificates \
    libssl-dev libffi-dev
fi
ok "Build tools ready"

# ─── 2. Rust toolchain ────────────────────────────────────────────────────────
hdr "2/7  Rust toolchain (MSRV 1.96.0)"
if command -v rustup &>/dev/null; then
  log "rustup already installed — updating..."
  rustup update stable
else
  log "Installing rustup..."
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- \
    --no-modify-path --default-toolchain stable -y
  # shellcheck disable=SC1090
  source "$HOME/.cargo/env"
fi

rustup toolchain install stable
rustup component add clippy rustfmt
ok "Rust $(rustc --version)"

# Export Cargo to PATH for the rest of the script
export PATH="$HOME/.cargo/bin:$PATH"

# ─── 3. Optional: LLVM 18 (JIT backend) ───────────────────────────────────────
if $OPT_LLVM; then
  hdr "3a/7  LLVM 18 (JIT backend, feature 'jit')"
  if command -v llvm-18-config &>/dev/null; then
    ok "LLVM 18 already installed"
  else
    log "Installing LLVM 18..."
    if command -v apt-get &>/dev/null; then
      sudo apt-get install -y llvm-18 llvm-18-dev libpolly-18-dev clang-18
    else
      warn "LLVM 18: install manually from https://releases.llvm.org/download.html"
    fi
  fi

  LLVM_PREFIX="/usr/lib/llvm-18"
  echo "export LLVM_SYS_181_PREFIX=${LLVM_PREFIX}" >> "$HOME/.ayize-env"
  ok "LLVM 18: export LLVM_SYS_181_PREFIX=${LLVM_PREFIX}"

  log "Smoke-building with --features jit..."
  LLVM_SYS_181_PREFIX="${LLVM_PREFIX}" cargo build -p ayize-cli --features jit --quiet
  ok "JIT build successful"
fi

# ─── 3b. Optional: GPU wgpu (Vulkan/Metal/DX12) ───────────────────────────────
if $OPT_GPU_WGPU && ! $OPT_GPU_CUDA; then
  hdr "3b/7  GPU — wgpu (portable, Vulkan/Metal/DX12)"
  log "Installing Vulkan loader and tools..."
  apt_install libvulkan1 vulkan-tools libvulkan-dev spirv-tools

  log "Building with --features gpu-wgpu..."
  cargo build -p ayize-hal --features gpu-wgpu --quiet
  ok "wgpu GPU build successful"
fi

# ─── 3c. Optional: GPU CUDA (NVIDIA) ──────────────────────────────────────────
if $OPT_GPU_CUDA; then
  hdr "3c/7  GPU — CUDA (NVIDIA)"
  if command -v nvcc &>/dev/null; then
    ok "CUDA already installed: $(nvcc --version | grep release | head -1)"
  else
    warn "CUDA not found. Install from: https://developer.nvidia.com/cuda-downloads"
    warn "After installing, re-run: ./bootstrap.sh --gpu-cuda"
    warn "Skipping GPU CUDA build..."
  fi

  if command -v nvcc &>/dev/null; then
    export CUDA_PATH="${CUDA_PATH:-/usr/local/cuda}"
    export PATH="$CUDA_PATH/bin:$PATH"
    export LD_LIBRARY_PATH="$CUDA_PATH/lib64:${LD_LIBRARY_PATH:-}"
    {
      echo "export CUDA_PATH=${CUDA_PATH}"
      echo "export PATH=\"$CUDA_PATH/bin:\$PATH\""
      echo "export LD_LIBRARY_PATH=\"$CUDA_PATH/lib64:\$LD_LIBRARY_PATH\""
    } >> "$HOME/.ayize-env"

    log "Building with --features gpu-cuda..."
    cargo build -p ayize-hal --features gpu-cuda --quiet
    ok "CUDA GPU build successful"
  fi
fi

# ─── 4. Optional: MPI (distributed training) ──────────────────────────────────
if $OPT_MPI; then
  hdr "4/7  MPI — OpenMPI (distributed training, feature 'mpi')"
  if command -v mpirun &>/dev/null; then
    ok "OpenMPI already installed: $(mpirun --version 2>&1 | head -1)"
  else
    log "Installing OpenMPI..."
    apt_install libopenmpi-dev openmpi-bin
  fi

  log "Building with --features mpi..."
  cargo build --workspace --features mpi --quiet
  ok "MPI build successful"
  log "Usage: mpirun -np 4 ayize run distributed_training.az"
fi

# ─── 5. Optional: Python vLLM (production serving) ───────────────────────────
if $OPT_VLLM; then
  hdr "5/7  Python vLLM (production inference server)"

  # Python 3.10+
  if ! command -v python3 &>/dev/null || ! python3 -c "import sys; assert sys.version_info >= (3,10)" 2>/dev/null; then
    log "Installing Python 3.11..."
    apt_install python3.11 python3.11-venv python3.11-dev python3-pip
    update-alternatives --install /usr/bin/python3 python3 /usr/bin/python3.11 1 2>/dev/null || true
  fi

  log "Creating Python virtual environment at ~/.ayize-vllm/..."
  python3 -m venv "$HOME/.ayize-vllm"
  # shellcheck disable=SC1090
  source "$HOME/.ayize-vllm/bin/activate"

  pip install --upgrade pip --quiet

  if command -v nvcc &>/dev/null; then
    log "CUDA detected — installing vLLM with GPU support..."
    pip install vllm --quiet
    ok "vLLM with CUDA installed"
  else
    log "No CUDA detected — installing vLLM CPU-only mode..."
    pip install "vllm[cpu]" --quiet 2>/dev/null || \
      pip install vllm --quiet 2>/dev/null || \
      warn "vLLM install failed — check Python version and CUDA availability"
  fi

  deactivate 2>/dev/null || true

  echo "export AYIZE_VLLM_VENV=\"$HOME/.ayize-vllm\"" >> "$HOME/.ayize-env"
  ok "vLLM virtual environment: $HOME/.ayize-vllm"

  cat <<'EOF'

  ┌─────────────────────────────────────────────────────────────────┐
  │  vLLM + Ayize integration                                       │
  │                                                                 │
  │  # 1. Start the vLLM Python server                              │
  │  source ~/.ayize-vllm/bin/activate                              │
  │  python -m vllm.entrypoints.openai.api_server \                 │
  │    --model meta-llama/Llama-3-8b-instruct \                     │
  │    --port 8001                                                  │
  │                                                                 │
  │  # 2. Use from Ayize (OpenAI-compatible endpoint)               │
  │  import http                                                    │
  │  let r = http.post("http://localhost:8001/v1/chat/completions", │
  │    { "model": "llama3", "messages": [...] })?                   │
  │                                                                 │
  │  # 3. Or use the Ayize serve module (in-process)                │
  │  import serve                                                   │
  │  serve.openai(model, "0.0.0.0:8000")                            │
  └─────────────────────────────────────────────────────────────────┘

  # In-process vLLM simulation (no Python server needed):
  import vllm
  let r = vllm.simulate(6, 2, [[3,4],[3,5],[3,6]])
  print(r)  // {completed: 3, steps: 11, ...}

EOF
fi

# ─── 6. Optional: VSCode/Antigravity extension ────────────────────────────────
if $OPT_VSIX; then
  hdr "6/7  VSCode / Antigravity IDE extension"

  # Node.js 20+
  if ! command -v node &>/dev/null || ! node -e "process.exit(+process.version.slice(1)<20)" 2>/dev/null; then
    log "Installing Node.js 20..."
    curl -fsSL https://deb.nodesource.com/setup_20.x | sudo -E bash - 2>/dev/null
    apt_install nodejs
  fi
  ok "Node.js $(node --version)"

  log "Installing vsce..."
  npm install -g @vscode/vsce --quiet 2>/dev/null || \
    npm install -g vsce --quiet
  ok "vsce $(vsce --version)"

  log "Building VSCode extension..."
  (
    cd "$(dirname "$0")/tools/vscode-extension"
    npm ci --silent
    npm run compile 2>&1 | tail -3
    # Sem --no-dependencies: o extension.js importa o vscode-languageclient em runtime.
    npx vsce package
    VSIX=$(ls ayize-*.vsix | sort -V | tail -1)
    echo "VSIX: $VSIX"

    # Install in VSCode if available
    if command -v code &>/dev/null; then
      code --install-extension "$VSIX" --force 2>&1 | tail -1
      ok "Installed in VSCode"
    fi

    # Install in Antigravity IDE if available
    ANTI_CLI="$HOME/.local/share/antigravity-ide/bin/antigravity-ide"
    if [ -x "$ANTI_CLI" ]; then
      "$ANTI_CLI" --install-extension "$VSIX" --force 2>&1 | tail -1
      ok "Installed in Antigravity IDE"
    fi
  )
fi

# ─── 7. Build & install the Ayize binary ─────────────────────────────────────
hdr "7/7  Build & install Ayize binary"

BUILD_FLAGS=""
$OPT_LLVM      && BUILD_FLAGS="$BUILD_FLAGS --features jit"
$OPT_GPU_CUDA  && command -v nvcc &>/dev/null && BUILD_FLAGS="$BUILD_FLAGS --features gpu-cuda"
$OPT_GPU_WGPU  && ! $OPT_GPU_CUDA && BUILD_FLAGS="$BUILD_FLAGS --features gpu-wgpu"
$OPT_MPI       && BUILD_FLAGS="$BUILD_FLAGS --features mpi"

log "cargo build --release -p ayize-cli ${BUILD_FLAGS:-}..."
# shellcheck disable=SC2086
$OPT_LLVM && LLVM_SYS_181_PREFIX="${LLVM_SYS_181_PREFIX:-/usr/lib/llvm-18}" \
  cargo build --release -p ayize-cli $BUILD_FLAGS 2>&1 | tail -3 || \
  cargo build --release -p ayize-cli 2>&1 | tail -3

INSTALL_DIR="$HOME/.ayize/bin"
mkdir -p "$INSTALL_DIR"
cp target/release/ayize "$INSTALL_DIR/ayize"
chmod +x "$INSTALL_DIR/ayize"
ok "Binary installed: $INSTALL_DIR/ayize"

# ─── Shell PATH setup ─────────────────────────────────────────────────────────
EXPORT_LINE="export PATH=\"$HOME/.ayize/bin:\$HOME/.cargo/bin:\$PATH\""
for rc in "$HOME/.bashrc" "$HOME/.zshrc" "$HOME/.profile"; do
  if [ -f "$rc" ] && ! grep -q ".ayize/bin" "$rc" 2>/dev/null; then
    echo "$EXPORT_LINE" >> "$rc"
    log "Added PATH to $rc"
  fi
done

# ─── Final verification ────────────────────────────────────────────────────────
export PATH="$INSTALL_DIR:$HOME/.cargo/bin:$PATH"

hdr "Verification"
ayize --version
ayize serve --help | grep -E "doc|dev|--az" | head -3
echo

log "Running conformance suite..."
cargo test -p ayize-cli --test conformance --quiet 2>&1 | tail -3
ok "Conformance suite passed"

log "Running gradient check..."
cargo test -p ayize-stdlib -- gradient --quiet 2>&1 | tail -3
ok "Gradient check passed"

# ─── Summary ──────────────────────────────────────────────────────────────────
hdr "Bootstrap complete"
echo -e "${BOLD}Ayize is ready!${NC}"
echo
echo -e "  ${CYAN}ayize run hello.az${NC}           — run a .az program"
echo -e "  ${CYAN}ayize repl${NC}                   — interactive REPL"
echo -e "  ${CYAN}ayize serve doc${NC}              — language docs in browser"
echo -e "  ${CYAN}ayize serve dev --az${NC}         — Rust internals + .az side-by-side"
echo -e "  ${CYAN}cargo test --workspace${NC}       — full test suite"

if $OPT_VLLM; then
  echo
  echo -e "  ${CYAN}source ~/.ayize-vllm/bin/activate${NC}  — activate vLLM Python env"
fi

if [ -f "$HOME/.ayize-env" ]; then
  echo
  warn "Add to your shell profile: ${CYAN}source ~/.ayize-env${NC}"
fi

echo
