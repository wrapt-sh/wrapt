# @wrapt/plugin-web-sdk

Screens of a Wrapt plugin: the types, the libraries that Wrapt shares with plugins, and the command
that builds the `web/` part of a plugin's package.

Wrapt loads the screens while it runs. A plugin's code is not a part of Wrapt's build, and Wrapt needs
no change for a new plugin.

## Get it

The SDK is not on npm yet. Take the packed file of the Wrapt version you build for, or make it from a
tag of this repository:

```sh
pnpm install && pnpm --filter @wrapt/plugin-web-sdk pack:sdk ~/Downloads
```

In the plugin's repository, install the file and the shared libraries that you import. Their types
come from there; the code is always the copy in the running Wrapt. `shared.json` has the versions:

```sh
npm install --save-dev ./wrapt-plugin-web-sdk-0.1.0.tgz \
  react@19.3.1 react-dom@19.3.1 @types/react@19.3.0 @types/react-dom@19.3.0 \
  @tanstack/react-query@5.104.4 @tanstack/react-router@1.170.45
```

## The web folder

```text
wrapt-plugin.json
web/
  tsconfig.json        { "extends": "@wrapt/plugin-web-sdk/tsconfig.plugin.json", "include": ["."] }
  manifest.ts          default export: defineModule({ … }), or a list of them
  routes/index.tsx     each file exports a Route: pluginRoute('/counters/')({ … })
  routes/$key.tsx
```

`examples/counters` is a whole plugin with a page, a page for one counter, a search result, a command,
a settings section, and a section that it adds to a task.

The manifest names what the plugin adds. Give screens to it with `lazy(() => import('./Screen'))`, so
that the page loads only the manifest at the start. The build runs the manifest without a page to
learn the names in the menu, so it must not use `window` or `document` while it loads.

## Import

| From                                                                                         | What                                                            |
| -------------------------------------------------------------------------------------------- | --------------------------------------------------------------- |
| `@wrapt/plugin-web-sdk`                                                                      | the manifest, routes, entities, people, data, parts of a screen |
| `@wrapt/plugin-web-sdk/ui`                                                                   | the UI kit                                                      |
| `@wrapt/plugin-web-sdk/editor`                                                               | the text editor                                                 |
| `@wrapt/plugin-web-sdk/api`                                                                  | the API client: errors, keys, files, references                 |
| `react`, `react/jsx-runtime`, `react-dom`, `@tanstack/react-query`, `@tanstack/react-router` | the copy that Wrapt uses                                        |

Any other library becomes a part of the plugin. The build puts its licence in
`THIRD_PARTY_NOTICES.md`, and refuses other parts of Wrapt and second copies of a shared library.

## Styles

Use the utility classes of Wrapt's theme. The build makes a sheet of the classes in your files, and
its rules reach only elements whose `className` your plugin wrote. Colours follow light, dark and
skins, because the sheet uses the variables of the page.

A style file of your own is fine. Start each selector with a class that only your plugin has.

## Build and develop

```sh
npx wrapt-plugin-web build --out package/web               # checks the types, then builds
npx wrapt-plugin-web dev --wrapt http://localhost:8080     # shows the screens in a Wrapt that runs
```

`package` is the folder that `wrapt plugin pack` takes; `wrapt-plugin.json` can be there or next to
`web`. The server reads `web/plugin-web.json`, which the build writes.

`dev` opens an address of its own. Everything but your screens comes from the Wrapt you name, and the
page loads again after each change. Sign in with a password there: other ways of signing in return to
the address of that Wrapt.

## Add to the screens of another plugin

A plugin offers a place with `defineExtensionPoint`, and others fill it with `contribute`. The two do
not import each other: a point has an id and a version, and matches when both are the same.

```ts
// The plugin that offers it: what a contribution has, the id and the version.
interface NoteExtra {
  Section: SlotComponent<{ note: string }>;
}
export const noteExtras = defineExtensionPoint<NoteExtra>('notes.extras', '1');
const extras = useContributions(noteExtras); // in a component: each has the `module` and the `impl`

// Another plugin repeats those lines, and in its manifest:
contributes: [contribute(noteExtras, { Section: lazy(() => import('./NoteSection')) })],
```

Sections of a task have a point in the SDK: `taskExtrasPoint`. Without the other plugin, or with
another version of the point, nothing is shown and nothing breaks. Change the number when you change
the shape.

A point takes any number of contributions. With `{ slot: 'single' }` as the last argument it takes
one: the first plugin has it, what a second one adds is refused, and Admin → Plugins names both.

## Versions

The SDK has its own version. A plugin runs in a Wrapt whose SDK has the same major version and is not
older. Before 1.0 a new minor version counts as major. Wrapt compares the versions before it asks for
any code of the plugin, and Admin → Plugins says why a plugin's screens are not there.
