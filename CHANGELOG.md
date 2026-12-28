# Changelog

What people who use or run Wrapt will notice. The newest change comes first.

## Unreleased

- **Revenue on your own server:** `wrapt server up --with-analytics` adds what Revenue needs to a new or an existing server. It needs no access to Docker.
- **Revenue:** the first administrator who opens it is asked who may see the numbers and which Stripe account to read, and then sees how far the import is. The first import starts at once instead of at night, and the first numbers cover all of it.
- **CRM:** the first administrator who opens the CRM of a project is asked where deal values come from: Stripe prices, or a value typed on each deal. It can be skipped and opened again from the CRM's settings.
- **Installations:** a server that you run yourself accepts live Stripe keys.
- **Admin:** Users, Grants and the sign-in requests know everybody, not only the first 50 people.
