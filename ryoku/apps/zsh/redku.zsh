[[ ${__REDKU_ZSH_LOADED:-0} == 1 ]] && return
__REDKU_ZSH_LOADED=1

_redku_env=${XDG_CONFIG_HOME:-$HOME/.config}/redku-terminal/env.sh
[[ -r $_redku_env ]] || _redku_env=${${(%):-%N}:A:h}/../terminal-shell/env.sh
[[ -r $_redku_env ]] && source "$_redku_env"
unset _redku_env

[[ -o interactive ]] || return

_redku_desktop_env=${XDG_CONFIG_HOME:-$HOME/.config}/redku-terminal/desktop-display.sh
[[ -r $_redku_desktop_env ]] || _redku_desktop_env=${${(%):-%N}:A:h}/../terminal-shell/desktop-display.sh
[[ -r $_redku_desktop_env ]] && source "$_redku_desktop_env"
unset _redku_desktop_env

command -v redku-fastfetch >/dev/null 2>&1 && redku-fastfetch

_redku_prompt=${REDKU_ZSH_PROMPT:-starship}
_redku_omz=0
if [[ -r ${ZSH:-/usr/share/oh-my-zsh}/oh-my-zsh.sh ]]; then
  export ZSH=${ZSH:-/usr/share/oh-my-zsh}
  export ZSH_CUSTOM=${ZSH_CUSTOM:-${XDG_CONFIG_HOME:-$HOME/.config}/zsh/oh-my-zsh}
  DISABLE_AUTO_UPDATE=true
  ZSH_COMPDUMP=${XDG_CACHE_HOME:-$HOME/.cache}/zsh/zcompdump
  (( ${+plugins} )) || plugins=(git)
  if [[ $_redku_prompt == oh-my-zsh ]]; then
    : ${ZSH_THEME:=robbyrussell}
  else
    ZSH_THEME=""
  fi
  source "$ZSH/oh-my-zsh.sh"
  _redku_omz=1
fi

if [[ $_redku_prompt != oh-my-zsh || $_redku_omz != 1 ]]; then
  command -v starship >/dev/null 2>&1 && eval "$(starship init zsh)"
fi
command -v zoxide >/dev/null 2>&1 && eval "$(zoxide init zsh --cmd cd)"
command -v mise >/dev/null 2>&1 && eval "$(mise activate zsh)"
command -v fzf >/dev/null 2>&1 && eval "$(fzf --zsh)"

if (( ! _redku_omz )); then
  autoload -Uz compinit
  _cache=${XDG_CACHE_HOME:-$HOME/.cache}/zsh
  mkdir -p "$_cache"
  compinit -d "$_cache/zcompdump"
  unset _cache
fi

_redku_source_first() {
  local _redku_plugin
  for _redku_plugin in "$@"; do
    if [[ -r $_redku_plugin ]]; then
      source "$_redku_plugin"
      return
    fi
  done
  return 1
}

_redku_source_first \
  /usr/share/zsh/plugins/zsh-autosuggestions/zsh-autosuggestions.zsh \
  /usr/share/zsh-autosuggestions/zsh-autosuggestions.zsh || true
_redku_source_first \
  /usr/share/zsh/plugins/zsh-history-substring-search/zsh-history-substring-search.zsh || true
_redku_source_first \
  /usr/share/zsh/plugins/zsh-syntax-highlighting/zsh-syntax-highlighting.zsh \
  /usr/share/zsh-syntax-highlighting/zsh-syntax-highlighting.zsh || true
unset -f _redku_source_first

_redku_palette=${XDG_CONFIG_HOME:-$HOME/.config}/zsh/redku-colors.zsh
if [[ -r $_redku_palette ]]; then
  source "$_redku_palette"
else
  ZSH_AUTOSUGGEST_HIGHLIGHT_STYLE='fg=#949699'
  if (( ${+parameters[ZSH_HIGHLIGHT_STYLES]} )); then
    ZSH_HIGHLIGHT_STYLES[default]='fg=#F1F3E4'
    ZSH_HIGHLIGHT_STYLES[command]='fg=#e2342a'
    ZSH_HIGHLIGHT_STYLES[hashed-command]='fg=#e2342a'
    ZSH_HIGHLIGHT_STYLES[builtin]='fg=#e2342a'
    ZSH_HIGHLIGHT_STYLES[function]='fg=#e2342a'
    ZSH_HIGHLIGHT_STYLES[alias]='fg=#e2342a'
    ZSH_HIGHLIGHT_STYLES[suffix-alias]='fg=#e2342a'
    ZSH_HIGHLIGHT_STYLES[global-alias]='fg=#e2342a'
    ZSH_HIGHLIGHT_STYLES[reserved-word]='fg=#e83b30'
    ZSH_HIGHLIGHT_STYLES[precommand]='fg=#e83b30'
    ZSH_HIGHLIGHT_STYLES[commandseparator]='fg=#e83b30'
    ZSH_HIGHLIGHT_STYLES[single-hyphen-option]='fg=#CCD0CF'
    ZSH_HIGHLIGHT_STYLES[double-hyphen-option]='fg=#CCD0CF'
    ZSH_HIGHLIGHT_STYLES[single-quoted-argument]='fg=#A3C293'
    ZSH_HIGHLIGHT_STYLES[double-quoted-argument]='fg=#A3C293'
    ZSH_HIGHLIGHT_STYLES[dollar-quoted-argument]='fg=#A3C293'
    ZSH_HIGHLIGHT_STYLES[redirection]='fg=#8AA9CC'
    ZSH_HIGHLIGHT_STYLES[named-fd]='fg=#8AA9CC'
    ZSH_HIGHLIGHT_STYLES[numeric-fd]='fg=#8AA9CC'
    ZSH_HIGHLIGHT_STYLES[globbing]='fg=#93D4E0'
    ZSH_HIGHLIGHT_STYLES[history-expansion]='fg=#93D4E0'
    ZSH_HIGHLIGHT_STYLES[comment]='fg=#949699'
    ZSH_HIGHLIGHT_STYLES[unknown-token]='fg=#FF6B6B'
  fi
fi
unset _redku_palette

if (( $+functions[history-substring-search-up] )); then
  bindkey '^[[A' history-substring-search-up
  bindkey '^[[B' history-substring-search-down
  bindkey '^P' history-substring-search-up
  bindkey '^N' history-substring-search-down
fi

if command -v eza >/dev/null 2>&1; then
  alias ls='eza -lh --group-directories-first --icons=auto'
  alias lsa='ls -a'
  alias lt='eza --tree --level=2 --long --icons --git'
  alias lta='lt -a'
fi

_redku_cfg=${XDG_CONFIG_HOME:-$HOME/.config}
[[ -r $_redku_cfg/zsh/user.zsh ]] && source "$_redku_cfg/zsh/user.zsh"

unset _redku_prompt _redku_omz
unset _redku_cfg
