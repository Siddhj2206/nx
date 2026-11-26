# Puts the commands of nx's tool tier on PATH, after the system's own
# directories, so the image and the host tier keep their names, and their
# completions after fish's own (man finds their pages from PATH). Installed
# as /usr/share/fish/vendor_conf.d/nx.fish: a bootc image's fish reads its
# config from /usr/etc/fish, never /etc/fish/conf.d.
if not contains /var/lib/nx/current/bin $PATH
    set -gx --append PATH /var/lib/nx/current/bin
end
if not contains /var/lib/nx/current/share/fish/vendor_completions.d $fish_complete_path
    set -g --append fish_complete_path /var/lib/nx/current/share/fish/vendor_completions.d
end
