# Vendored GrowthBook JS core

Part of `@wrapt/flags-core` (DT9, plan decision D1; ADR-0070 "pinned to an exact version and vendored").

| | |
|---|---|
| Package | `@growthbook/growthbook` |
| Version | `1.8.0` (MIT) |
| Tarball | `https://registry.npmjs.org/@growthbook/growthbook/-/growthbook-1.8.0.tgz` |
| Integrity (npm `dist.integrity`) | `sha512-WlS5bCwm0EJQDdTNkiPGE1X9EdvU7BIaAbHP8pg/5xP1stRyUI7sPQMpC21p6B2c/VvgxatGn/tM+r0SYnhfQw==` |
| Licence | `growthbook/LICENSE`, fetched from `https://raw.githubusercontent.com/growthbook/growthbook/main/LICENSE` (the repository root licence: MIT "Expat" for everything outside the enterprise directories, which are not vendored here). The npm tarball and `packages/sdk-js` carry no licence file of their own. |

## Changes

None. Every file below is byte-identical to the file in the tarball
(`sdks/flags-core/src/vendor.test.ts` recomputes the SHA-256 of each one).

## Files

| Vendored path (under `growthbook/`) | SHA-256 | Bytes | Tarball path (under `package/`) |
|---|---|---|---|
| `core.mjs` | `955b45310b3626933db892b375f187cc7b39c5b910dc1ef199bc02d56d848211` | 34574 | `dist/esm/core.mjs` |
| `util.mjs` | `0fee321a7a02d4f0ae73b45a964027d8d9e62dd2847012a4cf55d8cc3241b192` | 9942 | `dist/esm/util.mjs` |
| `mongrule.mjs` | `2ddd40ac9263399c5311792074940ae0dfb431dce99b1be2fe3aa73505a017e2` | 10805 | `dist/esm/mongrule.mjs` |
| `sticky-bucket-service.mjs` | `44156ed44e94e717655c42425b76fc1659a076884717302ce6a74353f593eec1` | 7471 | `dist/esm/sticky-bucket-service.mjs` |
| `core.d.ts` | `0f36618dc44a3e67c2e6ce0dc5f06cd07b803566dc317f577a732f4554029dc0` | 2109 | `dist/core.d.ts` |
| `util.d.ts` | `63470dba4654ae5c56f5193f768b65971b846107498c65e2015fa06f0793cc73` | 1668 | `dist/util.d.ts` |
| `mongrule.d.ts` | `e3d88dc93f58bc3166b9ab72aeb45492b8f432efde05d21320dc0bffee79af5d` | 313 | `dist/mongrule.d.ts` |
| `sticky-bucket-service.d.ts` | `f93954ddb91ebc0f0fb63ea1e809c0dfed83bce04af4d0d8d1f5808b4a1ec2fc` | 5259 | `dist/sticky-bucket-service.d.ts` |
| `types/growthbook.d.ts` | `6cf5c11b308e41bd44a79d1922a1e6778d72483bcfc47cd7c0da16c0885d86e5` | 15946 | `dist/types/growthbook.d.ts` |
| `types/mongrule.d.ts` | `0f5d308eec69b9552cb7d092695329aa3f4aa4829d631c20b7e2aea4ab30f370` | 2283 | `dist/types/mongrule.d.ts` |
| `core.mjs.map` | `d57cb1cd03d2228cdaac0efc44fd8e4dbaa94353151c843b223b13db7379e63d` | 79525 | `dist/esm/core.mjs.map` |
| `util.mjs.map` | `1f84f62ae4cf7600fe4b2c0a266e1074c97ad0ace3bc42fbe4557f0f9a254f24` | 23799 | `dist/esm/util.mjs.map` |
| `mongrule.mjs.map` | `8032357c593291f939ca8ec7cbebfd9cef0973c6ea8e9c41fac9e5ed202a6eed` | 24204 | `dist/esm/mongrule.mjs.map` |
| `sticky-bucket-service.mjs.map` | `f9d5693310e88f91b627542391553c5bdd424c0e0d512dafa378fc46b1e7b985` | 18730 | `dist/esm/sticky-bucket-service.mjs.map` |

The `.mjs.map` files are vendored so that Vite and Vitest find the source maps the `.mjs` files point to.

Our own files next to them, not upstream and not hashed: `core.d.mts`, `util.d.mts`,
`mongrule.d.mts`, `sticky-bucket-service.d.mts` (one line each; TypeScript pairs a `.mjs`
file with a `.d.mts` file, upstream ships `.d.ts`), and `VENDOR.md` itself.
`types/growthbook.d.ts` imports its classes from `".."` (upstream's `index`), which is not
vendored: those types resolve to `any` (`skipLibCheck` is on), and the facade
(`src/gb.ts`) declares the few shapes it needs itself.

## Why these files and not the rest of the package

The four `.mjs` files are GrowthBook's evaluation core (`evalFeature`, `runExperiment`,
conditions, hashing, bucketing, sticky buckets) and import only each other. Not vendored:

- `GrowthBook.ts`: the browser client with the visual editor, `dom-mutator`, auto experiments,
  URL redirects and its own fetching;
- `GrowthBookClient` and `feature-repository`: GrowthBook's own delivery (HTTP, streaming,
  caches), replaced by ours (plan D5);
- plugins and the CJS and bundle builds.

`src/gb.ts` is the only importer of these files.

## Runtime note

`core.mjs` reads `process.env.NODE_ENV` for debug logging. That is fine in Node and Vitest;
the web build defines it as `"production"`.

## How to re-vendor

```sh
cd sdks/flags-core
node scripts/vendor-growthbook.mjs            # dry run: downloads, checks integrity, prints the manifest
node scripts/vendor-growthbook.mjs --write    # copies the files and the licence
```

To move to another version, change `VERSION`, `TARBALL` and `INTEGRITY` in the script (the
integrity comes from `pnpm view @growthbook/growthbook@<version> dist.integrity`), run it
with `--write`, replace the table above with the printed manifest, then run the GrowthBook
`cases.json` tests and the assignment vectors.
