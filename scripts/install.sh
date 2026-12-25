#!/usr/bin/env bash
set -euo pipefail

BIN_DIR="${HOME}/.local/bin"
CFG_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/svela"
DATA_DIR="${XDG_DATA_HOME:-$HOME/.local/share}"
APP_DIR="${DATA_DIR}/applications"
ICON_DIR="${DATA_DIR}/icons/hicolor/scalable/apps"
BASH_COMP_DIR="${DATA_DIR}/bash-completion/completions"
ZSH_COMP_DIR="${DATA_DIR}/zsh/site-functions"
FISH_COMP_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/fish/completions"

mkdir -p "$BIN_DIR" "$CFG_DIR" "$APP_DIR" "$ICON_DIR" "$BASH_COMP_DIR" "$ZSH_COMP_DIR" "$FISH_COMP_DIR"

if [ -f "target/release/svela" ]; then
  install -m 755 target/release/svela "$BIN_DIR/svela"
fi

install -m 755 scripts/sv "$BIN_DIR/sv"

# Tab completion for Bash, Zsh (including Oh-My-Zsh), and Fish
install -m 644 completions/sv.bash "$BASH_COMP_DIR/sv"
install -m 644 completions/_sv "$ZSH_COMP_DIR/_sv"
install -m 644 completions/sv.fish "$FISH_COMP_DIR/sv.fish"

if [ -d "${HOME}/.oh-my-zsh" ]; then
  OMZ_COMP_DIR="${ZSH_CUSTOM:-$HOME/.oh-my-zsh/custom}/completions"
  mkdir -p "$OMZ_COMP_DIR"
  install -m 644 completions/_sv "$OMZ_COMP_DIR/_sv"
fi

# Scalable icon and desktop entry
install -m 644 assets/svela.svg "$ICON_DIR/svela.svg"
sed "s|^Exec=.*|Exec=$BIN_DIR/svela|" assets/svela.desktop > "$APP_DIR/svela.desktop"
chmod 644 "$APP_DIR/svela.desktop"
gtk-update-icon-cache -f -t "$DATA_DIR/icons/hicolor" >/dev/null 2>&1 || true

if [ ! -f "$CFG_DIR/config.toml" ]; then
  cp config/svela.toml "$CFG_DIR/config.toml"
  echo "Configuration created at $CFG_DIR/config.toml"
else
  echo "Existing configuration preserved at $CFG_DIR/config.toml"
fi

echo "Installation complete. Make sure $BIN_DIR is in your PATH."
echo "Optional shell integration (OSC 7 CWD + OSC 133 prompt jumps / command output):"
echo "  Zsh:  eval \"\$(svela --init zsh)\"   (add to ~/.zshrc)"
echo "  Bash: eval \"\$(svela --init bash)\"  (add to ~/.bashrc)"
echo "  Fish: svela --init fish | source    (add to ~/.config/fish/config.fish)"
echo "For Zsh completions (when not using the Arch package), add to ~/.zshrc if needed:"
echo "  fpath=(\"$ZSH_COMP_DIR\" \$fpath) && autoload -Uz compinit && compinit"
