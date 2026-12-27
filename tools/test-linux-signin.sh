#!/bin/bash
# Tests the automatic sign-in with a real GDM and GNOME. Run as root, on a computer to throw away:
# it creates the user "sam" and changes how the computer starts.
set -u
[ -n "${GITHUB_ACTIONS:-}" ] || { echo "Only for a computer to throw away"; exit 1; }
bin=$(realpath "$1"); failed=0
ok() { if eval "$2"; then echo "ok    $1"; else echo "FAILED $1"; failed=1; fi; }
until_true() { for _ in $(seq 1 "$1"); do eval "$2" && return 0; sleep 0.5; done; return 1; }

modprobe vkms 2>/dev/null; echo "screens: $(ls /dev/dri 2>/dev/null | tr "\n" " ") $(cat /sys/class/drm/*/status 2>/dev/null | tr "\n" " ")"
systemctl stop gdm; systemctl set-default multi-user.target 2>/dev/null
# GitHub points every user at the folders of its own.
grep ^XDG_ /etc/environment; sed -i /^XDG_/d /etc/environment
useradd -m -s /bin/bash sam; echo 'sam ALL=(ALL) NOPASSWD: ALL' > /etc/sudoers.d/sam; echo sam:sam | chpasswd
systemctl start "user@$(id -u sam)"; sleep 2
uid=$(id -u sam); install -m 755 "$bin" /home/sam/dl
sam() { runuser -u sam -- env HOME=/home/sam USER=sam XDG_RUNTIME_DIR=/run/user/$uid DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/$uid/bus "$@"; }
c=/home/sam/.local/bin/onedesk-client; conf=/etc/gdm3/custom.conf; cp $conf before
desk() { loginctl list-sessions --no-legend | while read -r id u _; do
    [ "$u" = "$uid" ] && [[ $(loginctl show-session "$id" -p Type --value) =~ wayland|x11 ]] && [ "$(loginctl show-session "$id" -p State --value)" != closing ] && echo "$id"; done | head -1; }
is() { [ "$(loginctl show-session "$(desk)" -p "$1" --value)" = "$2" ]; }
stop() { systemctl stop gdm; until_true 40 '[ -z "$(desk)" ]'; sleep 2; }

sam /home/sam/dl install < /dev/null
ok "installing changes nothing about signing in" "cmp -s $conf before"
sleep 3
ok "the client runs without anybody signed in" "sam systemctl --user is-active -q onedesk-client && sam $c status | grep -q nobody"
[ $failed = 0 ] || { sam systemctl --user status onedesk-client --no-pager; sam $c status; journalctl -b --no-pager _UID=$uid | grep -i onedesk; }
# The same from the window, with a stand-in that presses the buttons.
mkdir /tmp/fake; cat > /tmp/fake/zenity <<'Z'
#!/bin/bash
echo "$*" >> /tmp/fake/said
case "$*" in *"Pair with a hub"*) echo "After a restart"; exit 1;; esac
Z
chmod 755 /tmp/fake/zenity; chmod 777 /tmp/fake
press() { sam PATH=/tmp/fake:$PATH $c window < /dev/null; }
press; ok "the window turns it on" "grep -qx AutomaticLogin=sam $conf && grep -q -- '--ok-label=Turn on' /tmp/fake/said"
press; ok "and off" "cmp -s $conf before && grep -q -- '--ok-label=Turn off' /tmp/fake/said"
systemctl set-default multi-user.target 2>/dev/null
sam $c signin on < /dev/null
ok "it runs from the start of the computer" "[ -e /var/lib/systemd/linger/sam ]"
ok "GDM signs sam in" "grep -qx AutomaticLogin=sam $conf"
ok "the rest of its settings is unchanged" "diff before $conf | grep -c '^<' | grep -qx 0"
ok "the computer starts with its desktop" '[ "$(systemctl get-default)" = graphical.target ]'
ok "it says so" "sam $c signin | grep -q 'locks the screen'"

systemctl start gdm; start=$(date +%s%N)
ok "sam is signed in" "until_true 60 '[ -n \"\$(desk)\" ]'"
ok "by GDM itself" "is Service gdm-autologin"
ok "the screen is locked" "until_true 60 'is LockedHint yes'"
echo "      $(( ($(date +%s%N) - start) / 1000000 )) ms after GDM started"
sam loginctl unlock-session "$(desk)"
ok "it can be unlocked" "until_true 20 'is LockedHint no'"
sleep 3; ok "and stays unlocked" "is LockedHint no"
stop

mv $c $c.gone; systemctl start gdm; until_true 60 '[ -n "$(desk)" ]'; first=$(desk)
ok "without the program it signs out" "until_true 90 '[ \"\$(desk)\" != \"$first\" ]'"
stop; mv $c.gone $c

mv /etc/sudoers.d/sam /root/sam; sam $c uninstall < /dev/null
ok "it stays installed if the sign-in can't be turned off" "[ -x $c ] && [ -e /home/sam/.config/systemd/user/onedesk-lock.service ]"
mv /root/sam /etc/sudoers.d/sam
sam $c uninstall < /dev/null
ok "uninstalling turns the sign-in off" "cmp -s $conf before"
ok "and removes the program and the lock" "[ ! -e $c ] && [ ! -e /home/sam/.config/systemd/user/onedesk-lock.service ]"
systemctl start gdm; sleep 8
ok "nobody is signed in any more" '[ -z "$(desk)" ]'
if [ $failed = 0 ]; then echo "All passed."; else journalctl -b --no-pager -u gdm -n 40; journalctl -b --no-pager _UID=$uid -n 80; loginctl list-sessions; fi
exit $failed
