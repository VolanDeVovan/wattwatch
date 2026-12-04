# Router setup (OpenWrt)

This puts a Mosquitto broker on an OpenWrt router, redirects the stations'
MQTT connections to it, and bridges each station to the EcoFlow cloud so the
app keeps working. Written against OpenWrt 25.12 (`apk`) and Mosquitto 2.0;
on 24.x and older use `opkg install` instead of `apk add`.

The router is a good home for the broker: it is always on, and it is the
device that sees the stations' traffic anyway. Any always-on Linux box on the
LAN works the same way; only step 4 (the redirect) has to happen on the
router.

In the examples the router is `192.168.0.1`, the machine you run `wattwatch`
from is `192.168.0.20`, and a station is `192.168.0.80`. Give every station a
static DHCP lease first.

## 1. Packages

```sh
apk add mosquitto-ssl ca-bundle conntrack
```

`mosquitto-ssl` brings `mosquitto_passwd`; `ca-bundle` is what the bridge
verifies the cloud with; `conntrack` lets you kick a station's existing
connection so it reconnects at once.

## 2. A certificate for the vendor's name

Stations connect to `mqtt-e.ecoflow.com:8883` over TLS but do not verify the
certificate. On your machine:

```sh
wattwatch cert -o cert
scp -O cert/server.crt cert/server.key root@192.168.0.1:/etc/mosquitto/
ssh root@192.168.0.1 'chmod 644 /etc/mosquitto/server.crt; chown mosquitto:mosquitto /etc/mosquitto/server.key; chmod 600 /etc/mosquitto/server.key'
```

(`scp -O`: OpenWrt's dropbear has no SFTP server.)

## 3. Capture each station's login

The bridge logs in to the cloud as the station, so you need the station's
MQTT client id, username and password. `wattwatch capture` stands in for the
cloud broker once and records them, together with the topics the station uses.

On your machine (any open TCP port; `8000` here):

```sh
wattwatch capture --listen 0.0.0.0:8000 -o station-pc.json
```

On the router, send that station's MQTT traffic there. Forward through the
router itself with `socat`, so replies come back the same way:

```sh
apk add socat
start-stop-daemon -S -b -m -p /tmp/capture.pid -x /usr/bin/socat -- \
  TCP-LISTEN:8884,bind=192.168.0.1,reuseaddr,fork TCP:192.168.0.20:8000

uci set firewall.station_pc=redirect
uci set firewall.station_pc.name='station-pc MQTT to local broker'
uci set firewall.station_pc.src=lan
uci set firewall.station_pc.src_ip=192.168.0.80
uci set firewall.station_pc.src_dport=8883
uci set firewall.station_pc.dest_ip=192.168.0.1
uci set firewall.station_pc.dest_port=8884
uci set firewall.station_pc.proto=tcp
uci set firewall.station_pc.target=DNAT
uci commit firewall && /etc/init.d/firewall reload
conntrack -D -s 192.168.0.80 -p tcp --dport 8883
```

The station reconnects within a few minutes (it backs off after failures).
`capture` prints the client id, username and the number of topics, and writes
everything, password included, to the file (mode 600). Repeat for every
station, then remove the forwarder:

```sh
start-stop-daemon -K -p /tmp/capture.pid; apk del socat
```

## 4. Redirect the stations to the broker

Point each redirect at Mosquitto's TLS port:

```sh
uci set firewall.station_pc.dest_port=8883
uci commit firewall && /etc/init.d/firewall reload
```

The rule only matches that station's traffic to port 8883; nothing else on
the network changes.

## 5. Users and access

Each station logs in with its own captured credentials; wattwatch gets a user
that may only read, plus write its own `wattwatch/` tree for `[publish]`.

The station's username and password are in its capture file
(`"username"`, `"password"`). On the router:

```sh
umask 077
touch /etc/mosquitto/passwd
mosquitto_passwd -b /etc/mosquitto/passwd '<station username>' '<station password>'   # per station
mosquitto_passwd -b /etc/mosquitto/passwd wattwatch '<a password of your choice>'
```

`/etc/mosquitto/acl`:

```
# Stations: their own topics only (the client id is the serial number).
pattern readwrite /sys/+/%c/#
pattern readwrite /ota/+/+/+/%c
pattern readwrite /ota/+/+/+/%c/reply

user wattwatch
topic read /sys/#
topic readwrite wattwatch/#
```

Mosquitto refuses (in future versions) or warns about files it does not own
or that others can read:

```sh
chown mosquitto:mosquitto /etc/mosquitto/passwd /etc/mosquitto/acl
chmod 600 /etc/mosquitto/passwd /etc/mosquitto/acl
```

## 6. Mosquitto config and the bridge

```sh
wattwatch bridge-config station-pc.json station-router.json > bridges.conf
```

prints one `connection` block per station: the cloud address, the station's
login, and its topics, those it subscribes to `in` and those it publishes
`out`. It holds the passwords, so treat it like the capture files.

`/etc/mosquitto/mosquitto.conf`:

```
per_listener_settings false
allow_anonymous false
password_file /etc/mosquitto/passwd
acl_file /etc/mosquitto/acl

# Stations, redirected here (TLS, as they expect).
listener 8883 192.168.0.1
certfile /etc/mosquitto/server.crt
keyfile /etc/mosquitto/server.key

# LAN clients such as wattwatch.
listener 1883 192.168.0.1

log_dest syslog
log_type error
log_type warning
log_type notice
connection_messages true

# ...then the output of `wattwatch bridge-config`.
```

```sh
cat bridges.conf | ssh root@192.168.0.1 'cat >> /etc/mosquitto/mosquitto.conf'
ssh root@192.168.0.1 'chown mosquitto:mosquitto /etc/mosquitto/mosquitto.conf; chmod 600 /etc/mosquitto/mosquitto.conf
  /etc/init.d/mosquitto enable; /etc/init.d/mosquitto restart
  conntrack -D -p tcp --dport 8883   # make the stations reconnect now'
```

## 7. Check

```sh
logread -e mosquitto | tail
```

should show, per station, the bridge connecting (`Connecting bridge cloud-<serial>`;
Mosquitto logs nothing more when that succeeds) and the station logging in
(`New client connected from 192.168.0.80 as <serial>`). The bridges show up as
the router's own connections to port 8883:

```sh
grep 'dport=8883 ' /proc/net/nf_conntrack | grep ESTABLISHED
```

From the LAN, `*_reply` topics arriving means the cloud answers through the
bridge:

```sh
mosquitto_sub -h 192.168.0.1 -u wattwatch -P '<password>' -t '/sys/#' -F '%t' | head
# Anonymous access must be refused:
mosquitto_sub -h 192.168.0.1 -t '#' -C 1     # Connection Refused: not authorised
```

Then run `wattwatch run` with `[broker] host = "192.168.0.1"` and the
`wattwatch` user, and check `wattwatch status`. The EcoFlow app should show
the stations online as before.

## Undo

```sh
uci delete firewall.station_pc && uci commit firewall && /etc/init.d/firewall reload
conntrack -D -s 192.168.0.80 -p tcp --dport 8883
```

The station goes back to the cloud on its next connection. Remove the
Mosquitto packages if nothing else uses them.

## Notes

- Firmware updates arrive through the bridge like everything else (`/ota/...`
  topics). A future firmware could start verifying the broker's certificate,
  which would end the redirect: the station would then fail to connect at
  all until the redirect is removed. Leave out the `/ota/.../upgrade` lines
  of a bridge block to keep updates from reaching a station.
- The bridge holds the station's own cloud credentials. If you re-pair a
  station in the app, capture it again.
