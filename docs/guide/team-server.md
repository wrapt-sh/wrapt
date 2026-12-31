---
title: A server for a team
description: Run Wrapt on a server with its own address and HTTPS, invite people, send mail, back up and upgrade.
---

For a team, Wrapt runs on a server that everyone can reach. It is the same program as on your computer, with an address and a certificate.

## What you need

- A Linux server with Docker, as described in [Install](./install.md#what-you-need).
- **Two names** that point to it: one for Wrapt and one for uploaded files, for example `wrapt.acme.example` and `files.wrapt.acme.example`. Files have their own name so that an uploaded file can never act as Wrapt.
- Ports 80 and 443 open to the people who use it.

## Start it with HTTPS

```sh
curl -fsSL https://wrapt.sh/install.sh | sh -s -- --cli
export PATH="$HOME/.local/bin:$PATH"
wrapt server up --domain wrapt.acme.example
```

Wrapt gets the certificates by itself and renews them. The name for files is `files.` and your name, unless you choose another one with `--files-domain`.

Open the address and enter the setup code that the command printed. Then follow [First setup](./setup.md) and choose **My team**.

If you already have a reverse proxy, use that instead. The [self-hosting guide](../self-hosting.md#https-and-other-people) has the settings.

> **You used Wrapt without an account until now?** Create one first, under Settings, **Create your account**. A Wrapt without accounts works only on its own computer.

## Let people in

Invite people under **Admin › Users**. Each one is an admin, a member or a guest.

How they sign in is under **Admin › Sign-in**: with a password, or with your company's sign-in service if it supports OpenID Connect. For Google, create a client in the Google Cloud console and add it to `~/.workplace/server/extra.env`:

```sh
WRAPT__IDENTITY__GOOGLE__CLIENT_ID=…
WRAPT__IDENTITY__GOOGLE__CLIENT_SECRET=…
```

Run `wrapt server up` again after every change of this file.

## Send mail

Without mail, Wrapt shows you the links for invites and new passwords, and you pass them on. To send them, add your mail server to `extra.env`:

```sh
WRAPT__MAIL__TRANSPORT=smtp
WRAPT__MAIL__FROM=Wrapt <wrapt@acme.example>
WRAPT__MAIL__SMTP__HOST=smtp.acme.example
WRAPT__MAIL__SMTP__PORT=587
WRAPT__MAIL__SMTP__TLS=starttls
WRAPT__MAIL__SMTP__USERNAME=…
WRAPT__MAIL__SMTP__PASSWORD=…
```

## Give agents a machine

On a server for several people, agents never work on the server itself. Add a separate Linux machine for them. First let such machines connect:

```sh
wrapt server up --domain wrapt.acme.example --runner-links
```

Then continue with [Give agents a place to work](./threads.md#give-agents-a-place-to-work), which also says what is not ready yet.

## Back up

The parts belong together. Make them in this order, so that nothing in the database points to something that the other parts do not have yet.

**1. The database:**

```sh
mkdir -p -m 700 ~/wrapt-backup && cd ~/wrapt-backup
wrapt_compose() { (cd ~/.workplace/server && docker compose -f compose.selfhost.yaml "$@"); }
wrapt_volume() { docker run --rm -v "workplace_$1-data":/data:ro -v "$PWD":/backup debian:trixie-slim tar -czf "/backup/wrapt-$1.tar.gz" -C /data .; }

wrapt_compose exec -T postgres sh -c 'pg_dump -U "$POSTGRES_USER" -d "$POSTGRES_DB" --format=custom' > wrapt.dump
wrapt_compose exec -T postgres sh -c 'pg_dumpall -U "$POSTGRES_USER" --globals-only' > wrapt.globals.sql
```

**2. The files, and the plugins you installed from other people:**

```sh
wrapt_volume files
wrapt_volume plugins
```

**3. The analytics,** if you started Wrapt with `--with-analytics`. Visits and events are in a database of their own, which has to stop for the copy:

```sh
wrapt_compose stop clickhouse
wrapt_volume clickhouse
wrapt_compose start clickhouse
```

**4. The keys:** the file `~/.workplace/server/.env`. Without it, stored credentials cannot be read again.

Copy all of them to another machine, and keep them private. Try a restore once before you need it. The steps are in the [self-hosting guide](../self-hosting.md#restore).

## Upgrade

Read the [release notes](https://github.com/wrapt-sh/wrapt/releases) first. Then:

```sh
curl -fsSL https://wrapt.sh/install.sh | sh -s -- --cli
wrapt server upgrade
```

Wrapt copies the database, downloads the new version and restarts. The copy goes to `~/.workplace/server/backups`. If the new version does not start, the command prints how to go back.

An upgrade does not copy your files, plugins, analytics and keys. Your own backup has to do that.

## More

The [self-hosting guide](../self-hosting.md) also covers storing files in S3, moving Wrapt to another server, counting visits on your sites, and every setting.
