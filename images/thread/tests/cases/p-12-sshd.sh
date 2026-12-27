#!/usr/bin/env bash
# p-12-sshd (privileged): sshd listens only on 127.0.0.1, refuses passwords and plain keys, and
# accepts a certificate signed by the user CA from the environment document, for dev only.
# shellcheck source=../lib.sh
# shellcheck disable=SC2016,SC2088  # single-quoted scripts run inside the container; "~" in messages
source "$(dirname "$0")/../lib.sh"
require_priv

c="$(p_start sshd)" || { t_fail "start container"; t_done; }
if ! out="$(p_wait_running "$c" 240)"; then t_fail "systemd did not reach running" "$out"; t_done; fi

listen="$(docker exec "$c" ss -Hltn 2>&1)"
t_check "something listens on port 22" grep -qE ':22[[:space:]]' <<<"$listen"
t_eq "port 22 listens on 127.0.0.1 only" "" "$(awk '$4 ~ /:22$/ && $4 !~ /^127\.0\.0\.1:/' <<<"$listen")"
cfg="$(docker exec "$c" sshd -T 2>&1)"
for line in 'passwordauthentication no' 'kbdinteractiveauthentication no' 'permitrootlogin no' 'authorizedkeysfile none' \
  'listenaddress 127.0.0.1:22' 'trustedusercakeys /run/wrapt/ssh/user_ca.pub'; do
  t_check "effective config: $line" grep -qx "$line" <<<"$cfg"
done
dev_cfg="$(docker exec "$c" sshd -T -C user=dev,host=localhost,addr=127.0.0.1 2>&1)"
t_check "dev SSH uses the session wrapper" grep -qx 'forcecommand /usr/local/lib/wrapt/ssh-session' <<<"$dev_cfg"

# Two CAs, a user key and certificates are generated inside the container at test time; nothing
# of this is committed or leaves the container.
docker exec "$c" bash -c '
  set -e
  d=/tmp/sshtest; rm -rf $d; mkdir -p $d; cd $d
  ssh-keygen -q -t ed25519 -N "" -C wrapt-test-ca -f ca
  ssh-keygen -q -t ed25519 -N "" -C other-ca -f ca2
  ssh-keygen -q -t ed25519 -N "" -C test-user -f user
  ssh-keygen -q -s ca -I test-dev -n dev -V +1h user.pub;  mv user-cert.pub cert-dev.pub
  ssh-keygen -q -s ca2 -I other -n dev -V +1h user.pub;    mv user-cert.pub cert-ca2.pub
' || t_fail "generate the test CAs, key and certificates"
ca_pub="$(docker exec "$c" cat /tmp/sshtest/ca.pub)"
jq -n --arg ca "$ca_pub" '{version: 1, ssh_user_ca: $ca}' | docker exec -i "$c" /usr/local/sbin/wrapt-apply-environment || t_fail "apply-environment with ssh_user_ca"
docker exec "$c" systemctl restart ssh.service || t_fail "restart ssh"
sleep 1

sshopts='-o BatchMode=yes -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR -o ConnectTimeout=10 -o IdentitiesOnly=yes'
# shellcheck disable=SC2086
t_eq "a certificate signed by the CA logs in as dev" "dev" "$(docker exec "$c" ssh $sshopts -i /tmp/sshtest/user -o CertificateFile=/tmp/sshtest/cert-dev.pub dev@127.0.0.1 'id -un' 2>&1)"
# shellcheck disable=SC2086
t_eq "the session is in dev's home" "/data/home" "$(docker exec "$c" ssh $sshopts -i /tmp/sshtest/user -o CertificateFile=/tmp/sshtest/cert-dev.pub dev@127.0.0.1 'echo $HOME' 2>&1)"
# shellcheck disable=SC2086
t_check "an SSH exec channel runs true and exits 0" docker exec "$c" ssh $sshopts -i /tmp/sshtest/user -o CertificateFile=/tmp/sshtest/cert-dev.pub dev@127.0.0.1 true

# No binding has arrived in this case. Create the same dev-owned session the daemon creates;
# an interactive PTY must attach to it. detach-client exits only this SSH client.
t_check "create a dev tmux session for interactive SSH" docker exec -u dev "$c" tmux -S /run/wrapt/tmux.sock new-session -d -s th-12 -n shell
docker exec -u dev "$c" tmux -S /run/wrapt/tmux.sock set-option -t th-12 status off
docker exec -u dev "$c" tmux -S /run/wrapt/tmux.sock set-option -t th-12 default-shell /bin/bash
# shellcheck disable=SC2086
interactive="$(printf '%s\n' 'tmux display-message -p "WRAPT_SSH_SESSION=#{session_name}"; tmux detach-client' | docker exec -i -e TERM=xterm-256color "$c" timeout 30 ssh -tt $sshopts -i /tmp/sshtest/user -o CertificateFile=/tmp/sshtest/cert-dev.pub dev@127.0.0.1 2>&1)"
t_check "interactive SSH lands in tmux through ForceCommand" grep -q 'WRAPT_SSH_SESSION=th-12' <<<"$interactive"
# shellcheck disable=SC2086
t_fails "the dev certificate is refused for root" docker exec "$c" ssh $sshopts -i /tmp/sshtest/user -o CertificateFile=/tmp/sshtest/cert-dev.pub root@127.0.0.1 true
# shellcheck disable=SC2086
t_fails "a plain key without a certificate is refused" docker exec "$c" ssh $sshopts -i /tmp/sshtest/user dev@127.0.0.1 true
docker exec "$c" bash -c 'install -d -m 700 -o dev -g dev /data/home/.ssh; install -m 600 -o dev -g dev /tmp/sshtest/user.pub /data/home/.ssh/authorized_keys'
# shellcheck disable=SC2086
t_fails "authorized_keys is ignored (AuthorizedKeysFile none)" docker exec "$c" ssh $sshopts -i /tmp/sshtest/user dev@127.0.0.1 true
# shellcheck disable=SC2086
t_fails "password authentication is refused" docker exec "$c" ssh $sshopts -o PreferredAuthentications=password,keyboard-interactive -o PubkeyAuthentication=no dev@127.0.0.1 true
# shellcheck disable=SC2086
t_fails "a certificate from another CA is refused" docker exec "$c" ssh $sshopts -i /tmp/sshtest/user -o CertificateFile=/tmp/sshtest/cert-ca2.pub dev@127.0.0.1 true

t_done
