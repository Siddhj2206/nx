# shellcheck shell=sh
# Puts the commands of nx's tool tier on PATH, after the system's own
# directories, so the image and the host tier keep their names (design,
# *Name ownership*), and their completions where bash-completion looks
# (XDG_DATA_DIRS, after the system's; man finds their pages from PATH).
# Installed as /etc/profile.d/nx.sh.
case ":${PATH}:" in
*:/var/lib/nx/current/bin:*) ;;
*) PATH="${PATH:+$PATH:}/var/lib/nx/current/bin" && export PATH ;;
esac
# Unset means /usr/local/share:/usr/share; an empty entry would drop them.
case ":${XDG_DATA_DIRS:-}:" in
*:/var/lib/nx/current/share:*) ;;
*) XDG_DATA_DIRS="${XDG_DATA_DIRS:-/usr/local/share:/usr/share}:/var/lib/nx/current/share" && export XDG_DATA_DIRS ;;
esac
