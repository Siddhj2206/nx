#!/usr/bin/env bash
# The exposure of nx's units in the Neptuno test VM, after dev/vm-install.
# Run as root:
#   ~/.local/share/nx-vm/vm ssh 'bash -s' < tests/vm/security.sh
# fails if a unit's `systemd-analyze security` score got worse (higher) than
# the one recorded below. After a change that lowers one, print the scores
# and paste them over the recorded ones:
#   ~/.local/share/nx-vm/vm ssh 'bash -s -- record' < tests/vm/security.sh
set -euo pipefail
units=(nxd@x.service nx-sync.service nx-refresh.service nx-upgrade.service nx-select.service)
score() {
	systemd-analyze security --no-pager "$1" | sed -n 's/.*Overall exposure level for .*: \([0-9.]*\) .*/\1/p'
}
if [[ ${1:-} == record ]]; then
	for unit in "${units[@]}"; do
		echo "$unit $(score "$unit")"
	done
	exit 0
fi
# The recorded scores, as this script printed them with `record`.
baseline='
nxd@x.service 4.5
nx-sync.service 4.3
nx-refresh.service 4.3
nx-upgrade.service 4.3
nx-select.service 9.5
'
worse=0
for unit in "${units[@]}"; do
	now=$(score "$unit")
	was=$(awk -v u="$unit" '$1 == u { print $2 }' <<<"$baseline")
	if [[ -z $was ]]; then
		echo "FAIL: no recorded score for $unit" >&2
		worse=1
	elif awk -v n="$now" -v w="$was" 'BEGIN { exit !(n > w) }'; then
		echo "FAIL: $unit exposure $now, was $was" >&2
		worse=1
	else
		echo "$unit $now (recorded $was)"
	fi
done
[[ $worse == 0 ]] || exit 1
echo "security: ok"
