# shellcheck shell=sh
# Source this file to make the active nx profile visible to your shell.
NX_CURRENT=${NX_DATA_DIR:-${XDG_DATA_HOME:+$XDG_DATA_HOME/nx}}
NX_CURRENT=${NX_CURRENT:-$HOME/.local/share/nx}/current

case ":${PATH:-}:" in
*":$NX_CURRENT/bin:"*) ;;
*) PATH="${PATH:+$PATH:}$NX_CURRENT/bin" ;;
esac
case ":${PKG_CONFIG_PATH:-}:" in
*":$NX_CURRENT/lib/pkgconfig:"*) ;;
*) PKG_CONFIG_PATH="$NX_CURRENT/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}" ;;
esac
case ":${CPATH:-}:" in
*":$NX_CURRENT/include:"*) ;;
*) CPATH="$NX_CURRENT/include${CPATH:+:$CPATH}" ;;
esac
case ":${LD_RUN_PATH:-}:" in
*":$NX_CURRENT/lib:"*) ;;
*) LD_RUN_PATH="${LD_RUN_PATH:+$LD_RUN_PATH:}$NX_CURRENT/lib" ;;
esac
case ":${XDG_DATA_DIRS:-}:" in
*":$NX_CURRENT/share:"*) ;;
*) XDG_DATA_DIRS="${XDG_DATA_DIRS:-/usr/local/share:/usr/share}:$NX_CURRENT/share" ;;
esac
export NX_CURRENT PATH PKG_CONFIG_PATH CPATH LD_RUN_PATH XDG_DATA_DIRS
