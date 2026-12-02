# Dashboard authentication through Nginx

The following checks were run against a disposable Dashboard state directory and a separate Nginx 1.31.10 instance. Both listeners were on loopback. The TLS certificate, proxy user and MioBridge administrator were created for the test.

| Stage | Request | Observed response |
| --- | --- | --- |
| Legacy Basic Auth enabled | Anonymous HTTPS `GET /` | 401 with `WWW-Authenticate: Basic` |
| Before cutover | HTTPS password login after passing Basic Auth, then `GET /api/status` with the session | 200 for both requests |
| After cutover | Anonymous HTTPS `GET /` | 200, MioBridge form, no Basic challenge |
| After cutover | Anonymous `GET /api/status`, through HTTPS and directly on the Dashboard port | JSON 401 with `UNAUTHORIZED` on both paths |
| After cutover | Open `/manage`, submit the form and open the protected page | Desktop and mobile reached `/manage` with the session cookie |
| Rollback | Anonymous HTTPS `GET /` | 401 with `WWW-Authenticate: Basic` again |

## Reproduce the check

Use a test installation with its own dashboard provider and `MIOBRIDGE_CONFIG_DIR`. Run `miobridge auth init` as the test Dashboard user. Start it on loopback with `MIOBRIDGE_DASHBOARD_HOST=127.0.0.1 MIOBRIDGE_DASHBOARD_PORT=23540 miobridge dashboard foreground`.

In a second terminal, create an isolated Nginx prefix and an interactive Basic Auth test account. These instructions use an Nginx executable built with HTTP SSL and Basic Auth, plus `htpasswd` and OpenSSL.

```sh
umask 077
prefix=$(mktemp -d)
mkdir "$prefix/logs"
htpasswd -c "$prefix/users" proxy-test
openssl req -x509 -nodes -newkey rsa:2048 -days 1 -subj '/CN=localhost' \
  -keyout "$prefix/key.pem" -out "$prefix/cert.pem"
cat > "$prefix/access.inc" <<'EOF'
auth_basic "Legacy dashboard";
auth_basic_user_file users;
EOF
cp "$prefix/access.inc" "$prefix/access.legacy"
cat > "$prefix/nginx.conf" <<'EOF'
worker_processes 1;
pid nginx.pid;
error_log logs/error.log notice;
events { worker_connections 64; }
http {
    access_log off;
    client_body_temp_path client_body;
    proxy_temp_path proxy_temp;
    fastcgi_temp_path fastcgi_temp;
    uwsgi_temp_path uwsgi_temp;
    scgi_temp_path scgi_temp;
    server {
        listen 127.0.0.1:23543 ssl;
        server_name localhost;
        ssl_certificate cert.pem;
        ssl_certificate_key key.pem;
        location / {
            include access.inc;
            proxy_pass http://127.0.0.1:23540;
            proxy_set_header Host $http_host;
            proxy_set_header X-Forwarded-Proto $scheme;
            proxy_set_header X-Real-IP $remote_addr;
            proxy_http_version 1.1;
            proxy_buffering off;
            proxy_read_timeout 1h;
        }
    }
}
EOF
site_nginx() { nginx -p "$prefix/" -c nginx.conf -e "$prefix/logs/error.log" "$@"; }
site_nginx -t && site_nginx
curl -ksi https://127.0.0.1:23543/ | head -n 8
```

Visit `https://127.0.0.1:23543/manage` in a private test browser. Accept the isolated certificate, pass the Basic Auth prompt, then enter the MioBridge test account. Open `/api/status` in the same browser and verify HTTP 200. The following `-k` requests target the self-signed loopback test endpoint.

```sh
printf 'auth_basic off;\n' > "$prefix/access.inc"
site_nginx -t && site_nginx -s reload
curl -ksD - -o /dev/null https://127.0.0.1:23543/
curl -ksi https://127.0.0.1:23543/api/status
curl -si http://127.0.0.1:23540/api/status
```

Open `/manage` in a fresh private browser session, sign in and confirm the original URL and the protected page. The screenshots show the filled form immediately before submission. [Desktop](../images/quickstart-login.png) · [Mobile](../images/quickstart-login-mobile.png)

To check the login limit, use two clients with distinct source IPs as seen by Nginx. From the first, submit ten incorrect logins within one minute. An immediate login with valid credentials should receive 429. Within the same minute, valid credentials from the second IP should receive 200. The loopback-only listener above requires distinct local source addresses for this check.

Restore the saved site rules and verify the Basic challenge before shutting down the test processes.

```sh
cp "$prefix/access.legacy" "$prefix/access.inc"
site_nginx -t && site_nginx -s reload
curl -ksD - -o /dev/null https://127.0.0.1:23543/
site_nginx -s quit
```

Stop the foreground test Dashboard with Ctrl-C.
