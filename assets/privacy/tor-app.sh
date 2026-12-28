#!/bin/sh
# Written by tuxsculpt. Runs a program that can only connect through Tor: the firewall redirects
# everything from the group tuxsculpt-tor.
if [ "$(id -gn)" = tuxsculpt-tor ]; then
  exec "$@"
fi
# Only a command as 1 text can be passed on. Your own shell may read it, whichever that is, so the
# quoted program is in a variable that only sh reads.
TUXSCULPT_TOR_COMMAND=
for argument in "$@"; do
  # The dot keeps line breaks at the end, which $(...) would remove.
  quoted=$(printf '%s.' "$argument" | sed "s/'/'\\\\''/g")
  TUXSCULPT_TOR_COMMAND="$TUXSCULPT_TOR_COMMAND '${quoted%.}'"
done
export TUXSCULPT_TOR_COMMAND
exec @PROGRAM@ tuxsculpt-tor -c "exec /bin/sh -c 'eval \"exec \$TUXSCULPT_TOR_COMMAND\"'"
