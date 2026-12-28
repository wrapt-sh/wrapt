# Changelog

What people who use or run Wrapt will notice. The newest change comes first.

## Unreleased

- **Contacts:** an administrator can let four sources create contacts that Wrapt otherwise leaves out: product sign-ups, identified website visitors, meeting guests and paying Stripe customers. All four are off, and nothing changes until one is switched on. A switch counts from then on; the records from before are added only after a preview that shows how many there are. Such contacts stay out of the CRM until somebody adds them there, and people who were erased never come back. What a source wrote about a person is deleted when Wrapt no longer keeps the visit or the meeting it came from. For now this is in the API only (`GET /api/v1/directory/sources`); the settings page follows. The Record of Processing Activities lists each source with its purpose and state.
- **Contacts:** a company that is deleted in the CRM stays in Contacts while another part of Wrapt still uses it, as people already do. Restoring it in the CRM within 30 days brings everything back.
- **Contacts:** plugins can add their own identifiers, fields and sections to people, organizations and accounts. Revenue adds a company's Stripe customers and a Billing section, and Analytics adds the product users and accounts it knows of the contacts you already have. For now they are in the API answer of a contact (`GET /api/v1/directory/{ref}`). A plugin that runs as its own service sets its fields with the new permission `directory:write`.
- **Installing:** `install.sh --cli` installs only the `wrapt` command line, which starts a server with Docker (`docs/self-hosting.md`). Without the option it does the same, because there is no desktop app until it is signed. On Windows, `install.ps1` says so and names the way through WSL 2.
- **Upgrading your own server:** `wrapt server upgrade` downloads every image, the web app's included, before it changes anything, and refuses a version older than the running one. When it fails it says what still runs.
- **Admin:** Users, Grants and the sign-in requests know everybody, not only the first 50 people.
- **Web Analytics:** the first administrator who opens it is asked which site to measure, when visitors may be measured and how the site sends its visits, and then sees the first one arrive. It gives the forwarding rule for Cloudflare, Vercel, Caddy and nginx, and an agent can make both changes. It can be skipped and opened again from the settings.
- **Product Analytics:** the first administrator who opens it is asked which app to measure and where its events come from, gets the code for the app and a key for the server, and sees the first event arrive.
- **Visits on your own server:** `wrapt server up --with-analytics` also lets the server receive the visits of your sites. The server image has a table that gives a visitor's country; it is renewed with each release. A server that has the flag already gets both with `wrapt server upgrade`.
- **Consent:** a visitor whose country Wrapt cannot tell now gets the strictest rule of the site, and a rule for one state counts for the whole country when the state is not known. Before, such a visitor could be measured without being asked.
- **Revenue on your own server:** `wrapt server up --with-analytics` adds what Revenue needs to a new or an existing server. It needs no access to Docker.
- **Revenue:** the first administrator who opens it is asked who may see the numbers and which Stripe account to read, and then sees how far the import is. The first import starts at once instead of at night, and the first numbers cover all of it.
- **CRM:** the first administrator who opens the CRM of a project is asked where deal values come from: Stripe prices, or a value typed on each deal. It can be skipped and opened again from the CRM's settings.
- **Installations:** a server that you run yourself accepts live Stripe keys.
