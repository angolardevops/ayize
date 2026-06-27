#!/usr/bin/env bash
# Ayize OS Integration Installer
# Instala a integração nativa do Ayize no sistema Linux:
#   - MIME type (text/x-ayize, extensão .az)
#   - Aplicação .desktop (abre ficheiros .az no VS Code)
#   - bat syntax highlighting
#   - nano syntax highlighting
#   - vim/neovim syntax plugin + ftdetect
#   - bash/zsh shell completions
#   - binfmt_misc: ./script.az executa directamente
#   - VS Code extension
#
# Uso:
#   ./install.sh              # instalar tudo
#   ./install.sh --uninstall  # remover tudo
#
# Requer: ayize no PATH, sudo para bash_completion.d e binfmt_misc.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
AYIZE_BIN="${HOME}/.ayize/bin/ayize"
VSIX="${SCRIPT_DIR}/../vscode-extension/ayize-0.2.0.vsix"

RED='\033[0;31m'; GREEN='\033[0;32m'; BLUE='\033[0;34m'
YELLOW='\033[1;33m'; NC='\033[0m'

ok()   { echo -e "${GREEN}✓${NC} $1"; }
info() { echo -e "${BLUE}→${NC} $1"; }
warn() { echo -e "${YELLOW}!${NC} $1"; }
fail() { echo -e "${RED}✗${NC} $1"; }

uninstall() {
    info "A remover integração Ayize do SO..."
    rm -f ~/.local/share/mime/packages/ayize.xml && update-mime-database ~/.local/share/mime 2>/dev/null; ok "MIME type removido"
    rm -f ~/.local/share/applications/ayize.desktop && update-desktop-database ~/.local/share/applications 2>/dev/null; ok "Desktop entry removido"
    rm -f ~/.config/bat/syntaxes/ayize.sublime-syntax && bat cache --build 2>/dev/null; ok "bat syntax removida"
    rm -f ~/.config/nano/ayize.nanorc; sed -i '/ayize\.nanorc/d' ~/.nanorc 2>/dev/null; ok "nano nanorc removido"
    rm -f ~/.vim/syntax/ayize.vim ~/.vim/ftdetect/ayize.vim; ok "vim plugin removido"
    rm -f ~/.local/share/zsh/site-functions/_ayize; ok "zsh completion removida"
    sudo rm -f /etc/bash_completion.d/ayize 2>/dev/null && ok "bash completion removida" || warn "bash completion: requer sudo"
    if [ -f /proc/sys/fs/binfmt_misc/ayize ]; then
        echo -1 | sudo tee /proc/sys/fs/binfmt_misc/ayize > /dev/null && ok "binfmt_misc removido" || warn "binfmt_misc: requer sudo"
    fi
    echo -e "\n${GREEN}Desinstalação concluída.${NC}"
    exit 0
}

[[ "${1:-}" == "--uninstall" ]] && uninstall

echo -e "${BLUE}"
echo "╔═══════════════════════════════════════════════╗"
echo "║     Ayize OS Integration — Instalador v0.2    ║"
echo "╚═══════════════════════════════════════════════╝"
echo -e "${NC}"

# ── 1. Verificações ──────────────────────────────────────────────────────────
info "Verificando dependências..."
command -v ayize &>/dev/null && ok "ayize encontrado: $(ayize --version 2>/dev/null | head -1)" \
    || { fail "ayize não encontrado no PATH. Instalar primeiro: cargo install --path crates/ayize-cli --root ~/.ayize"; exit 1; }

# ── 2. MIME type ─────────────────────────────────────────────────────────────
info "Registando MIME type text/x-ayize..."
mkdir -p ~/.local/share/mime/packages
cp "${SCRIPT_DIR}/ayize.xml" ~/.local/share/mime/packages/ayize.xml
update-mime-database ~/.local/share/mime 2>/dev/null
ok "MIME type text/x-ayize registado (.az)"

# ── 3. XDG .desktop ──────────────────────────────────────────────────────────
info "Registando aplicação .desktop..."
mkdir -p ~/.local/share/applications
cp "${SCRIPT_DIR}/ayize.desktop" ~/.local/share/applications/ayize.desktop
update-desktop-database ~/.local/share/applications 2>/dev/null
xdg-mime default ayize.desktop text/x-ayize 2>/dev/null
ok "Associação de ficheiros: .az → Ayize (VS Code)"

# ── 4. bat syntax ────────────────────────────────────────────────────────────
if command -v bat &>/dev/null; then
    info "Instalando bat syntax highlighting..."
    mkdir -p ~/.config/bat/syntaxes
    cp "${SCRIPT_DIR}/ayize.sublime-syntax" ~/.config/bat/syntaxes/ayize.sublime-syntax
    bat cache --build 2>/dev/null
    ok "bat: 'bat ficheiro.az' mostra syntax highlighting"
else
    warn "bat não instalado — a ignorar (instalar: sudo apt install bat)"
fi

# ── 5. nano syntax ───────────────────────────────────────────────────────────
if command -v nano &>/dev/null; then
    info "Instalando nano syntax highlighting..."
    mkdir -p ~/.config/nano
    cp "${SCRIPT_DIR}/ayize.nanorc" ~/.config/nano/ayize.nanorc
    grep -q "ayize.nanorc" ~/.nanorc 2>/dev/null \
        || echo 'include ~/.config/nano/ayize.nanorc' >> ~/.nanorc
    ok "nano: 'nano ficheiro.az' mostra syntax highlighting"
else
    warn "nano não instalado — a ignorar"
fi

# ── 6. vim syntax ────────────────────────────────────────────────────────────
if command -v vim &>/dev/null || command -v nvim &>/dev/null; then
    info "Instalando vim/neovim syntax plugin..."
    mkdir -p ~/.vim/syntax ~/.vim/ftdetect
    cp "${SCRIPT_DIR}/vim/syntax/ayize.vim"   ~/.vim/syntax/ayize.vim
    cp "${SCRIPT_DIR}/vim/ftdetect/ayize.vim" ~/.vim/ftdetect/ayize.vim
    # neovim usa ~/.config/nvim/
    if command -v nvim &>/dev/null; then
        mkdir -p ~/.config/nvim/syntax ~/.config/nvim/ftdetect
        cp "${SCRIPT_DIR}/vim/syntax/ayize.vim"   ~/.config/nvim/syntax/ayize.vim
        cp "${SCRIPT_DIR}/vim/ftdetect/ayize.vim" ~/.config/nvim/ftdetect/ayize.vim
        ok "neovim: syntax + ftdetect instalados"
    fi
    ok "vim: 'vim ficheiro.az' mostra syntax highlighting"
else
    warn "vim/nvim não instalados — a ignorar"
fi

# ── 7. Shell completions ─────────────────────────────────────────────────────
info "Instalando shell completions..."
if command -v bash &>/dev/null; then
    if sudo cp /dev/stdin /etc/bash_completion.d/ayize < <(ayize completions bash) 2>/dev/null; then
        ok "bash completion instalada em /etc/bash_completion.d/ayize"
    else
        ayize completions bash > ~/.local/share/bash-completion/completions/ayize 2>/dev/null \
            && ok "bash completion instalada em ~/.local/share (sem root)" \
            || warn "bash completion: activar manualmente: source <(ayize completions bash)"
    fi
fi
if command -v zsh &>/dev/null; then
    mkdir -p ~/.local/share/zsh/site-functions
    ayize completions zsh > ~/.local/share/zsh/site-functions/_ayize
    ok "zsh completion instalada — adicionar ao fpath se necessário:"
    echo "    fpath=(~/.local/share/zsh/site-functions \$fpath)"
fi

# ── 8. binfmt_misc: ./script.az ──────────────────────────────────────────────
info "Configurando binfmt_misc para ./script.az..."
if [ -f /proc/sys/fs/binfmt_misc/status ]; then
    # Remover registo anterior se existir
    [ -f /proc/sys/fs/binfmt_misc/ayize ] && echo -1 | sudo tee /proc/sys/fs/binfmt_misc/ayize > /dev/null 2>&1 || true
    # Criar wrapper se não existir
    WRAPPER="${HOME}/.ayize/bin/ayize-shebang"
    if [ ! -f "${WRAPPER}" ]; then
        printf '#!/bin/bash\nexec %s run "$@"\n' "${AYIZE_BIN}" > "${WRAPPER}"
        chmod +x "${WRAPPER}"
    fi
    if echo ":ayize:E::az::${WRAPPER}:" | sudo tee /proc/sys/fs/binfmt_misc/register > /dev/null 2>&1; then
        ok "binfmt_misc: ./script.az executa directamente"
        echo "    Teste: chmod +x hello.az && ./hello.az"
    else
        warn "binfmt_misc: requer sudo. Activar manualmente:"
        echo "    echo ':ayize:E::az::${WRAPPER}:' | sudo tee /proc/sys/fs/binfmt_misc/register"
    fi
else
    warn "binfmt_misc não disponível neste kernel/container"
fi

# ── 9. VS Code extension ─────────────────────────────────────────────────────
if command -v code &>/dev/null && [ -f "${VSIX}" ]; then
    info "Instalando VS Code extension..."
    code --install-extension "${VSIX}" --force > /dev/null 2>&1
    ok "VS Code: extensão Ayize 0.2.0 instalada"
elif ! command -v code &>/dev/null; then
    warn "VS Code não encontrado — instalar manualmente: code --install-extension ${VSIX}"
fi

# ── Resumo ───────────────────────────────────────────────────────────────────
echo ""
echo -e "${GREEN}╔═══════════════════════════════════════════════╗"
echo    "║         Integração OS concluída!              ║"
echo    "╚═══════════════════════════════════════════════╝${NC}"
echo ""
echo "O que foi instalado:"
echo "  • MIME type:  text/x-ayize  (.az reconhecido pelo SO)"
echo "  • Ficheiros .az abrem no VS Code por omissão"
echo "  • bat ficheiro.az     → syntax highlighting"
echo "  • nano ficheiro.az    → syntax highlighting"
echo "  • vim/nvim ficheiro.az → syntax highlighting"
echo "  • ayize <TAB>          → auto-complete bash/zsh"
echo "  • ./script.az          → execução directa (binfmt_misc)"
echo "  • VS Code              → extensão Ayize 0.2.0"
echo ""
echo "Re-abre o terminal para as completions ficarem activas."
echo "Desinstalar:  ./install.sh --uninstall"
