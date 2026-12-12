#!/bin/sh
# Set any account's password, from minime. For when a password is lost (the admin's, Dec 2026).
#
#   ~/unified-media/deploy/set-password.sh            sets the admin's password
#   ~/unified-media/deploy/set-password.sh someuser   sets someuser's
#
# Asks for the new password twice without showing it, then hands it to the running um-api over
# stdin. Any password is accepted here: the app's rules apply only to its own forms.
set -eu
user=${1:-admin}
printf 'New password for %s: ' "$user"
stty -echo
read -r first
printf '\nAgain: '
read -r second
stty echo
printf '\n'
if [ "$first" != "$second" ]; then
  echo "The two passwords are different. Nothing changed." >&2
  exit 1
fi
printf '%s\n' "$first" | docker exec -i um-api /usr/local/bin/um-api set-password "$user"
