# Vendored: GrowthBook Go SDK

- Module: `github.com/growthbook/growthbook-golang` (MIT, see `LICENSE`)
- Version: `v0.6.0`
- Module hash (`go.sum`): `h1:6PWRRr59lBme4gMOHCHoaqWrttb4nf8CiEHEwz2kPow=`
- Used for: the evaluation core of `flags-go` (ADR-0070, ADR-0071; plan D1).

## Changes against upstream (exactly two)

1. Internal import paths `github.com/growthbook/growthbook-golang/internal/...` are rewritten to `github.com/wrapt-sh/flags-go/internal/growthbook/internal/...`.
2. `datasource_sse.go` is omitted (SSE streaming is "later" in ADR-0071 section 5), which drops the `go-sse` dependency.

Also not copied: all `*_test.go` files, `test_utils.go` (a test-only helper that imports `testing`), the module files, docs and `cases.json` (it lives in `sdks/conformance/vectors/flags/growthbook/`). `*_test.go` files in this directory are this repository's own.

## Manifest

SHA-256 of every vendored file as it is in this repository. The third column is the upstream hash for files the rewrite changed, `=` for byte-identical ones. `vendor_manifest_test.go` recomputes the first hash of every row.

| File | SHA-256 | Upstream SHA-256 |
|---|---|---|
| `attributes.go` | 9b3d4d9255d31559600aa764223f1fc915d5ac71f39a1c3565b063409de93da2 | = |
| `bucket_range.go` | f6b21826cfcd6aaa4e28affd1d6bde72cf261b4484ad1cf061e149b0fb28ae9d | = |
| `client_data.go` | eff7912660dd5ca60155c465c390831f550e98a2b36f62e59863f8ae33591120 | ee4604ad806e6b82f4e46ec3a253697a0e4d3763abedbec04c99a777bbf83b46 |
| `client_option.go` | 853b6214bd57e5dc577fef726012fc1f4adf5413aab872e631c3be764b31481e | 49447ff0fd642b1a50ba48571a40b1200c049013c8053b39bba203867c8af003 |
| `client.go` | aad63718ae099d614d178da08c7840551dc88ef34b250bb4722a9e1d5712aa7b | eb4a9eb87c88ac9ec00c729ed952e1666a70783e8f90731eb119ef47d31dd1a5 |
| `contextual_bandit.go` | a3ee44183072b9f04e91e3364fa8efb139dc9b13432c276931bd6c78d4545c84 | a06e34151f35fd9156959f98b6f890dff6d3660c059064816e6d8b5320a1b22e |
| `crypto.go` | 911ee5ab7a29f24d25f02ebe4b110c62720e3fcc272fc1f3e9cb1bb1d80d9df3 | = |
| `datasource_empty.go` | f7e4452e37981d2ed367d41d62008803b34e378273a3f101f7ebbf2400925f3f | = |
| `datasource_poll.go` | ed421307842df4e600b802c100c0f9d67efbcce433157203550eaef256e40eef | = |
| `datasource.go` | 5579d4798043415e78b7a581a5f0e4bff92ed599c0b5d3c78d46f0b789f41bd0 | = |
| `evaluator.go` | 16b79dc3bdae183360b33b1dfd2f3f73af78fc9c1b031e7e61296ba48b9c92cc | f797f49ca6ba2c4128f935fda2f298ac777e6fd114f3b4ce6c4dca69876ca620 |
| `event_logger.go` | 80070220ae06f1c8c79efab4fc62d9a02422baf77e28d8f16e58473949ff9da9 | 589b2b1208cb7a473e22a4d0de822523991cd247274e06e85a5db7f8d733f578 |
| `experiment_result.go` | b871407b6316ec9d9d259b9a284599b8a46752d0c3d8be74a5fc4c6f72355f39 | = |
| `experiment.go` | da33ad7e17b872bdde944ae4b8d6de4f5b1fc03416d58161285b3acba5701ff6 | aff4c7be48d8c6ef58fd79c573dc3f2046c2080152fc856bf7126737e4f56a06 |
| `feature_api.go` | 3b941fe22e0d4cc4702a95df5c9c98e1ea6792fbb80f5423819982a878517de7 | 223e3ef05cff1a8a1af1e733d77080883124102eeca74d8da5da28d3d4fa3106 |
| `feature_result.go` | 8ba31d592e1bad7345503b27758c15acbffd5a3fe8611ae992fc501d0b693ad5 | = |
| `feature_rule.go` | b5f1d244c722dd59984e7021b4d2aeee5f36bce29bcc630773c80740cd9f9b38 | cf95d39f1fac8035e4493983100ebf1ce61392f503c88e4f3cb3026cd1360e47 |
| `feature_value.go` | 8bc5e4cf2ac01a003faba991e70e43edba0a8f85f0f6a36bec82ffed61cedbaf | = |
| `feature.go` | fe18068a7641369fdb232bc24050e7cc9425cd1f4e5c2b1594290fc8f38b9c4c | = |
| `filter.go` | 3ddec5a3082b5bb2628e97d50c547dc61aaf48451958e9ffd16f48eefe131b83 | = |
| `growthbook.go` | b080c2e8e07a6fa83e38d703c14b085a22c6b2e7fb55a821e233779791ff148f | = |
| `hash.go` | 64c1d6cc0bab2f7a8de955d92db832282dbd9e03638522cdfc3ad369093dc2c4 | = |
| `internal/condition/all_cond.go` | 233b1509ed6cfa2308ebf0b3e50dd00c49feab3fa075d6e0cfb6ef23ebfb004a | a70ab0a9d3110e2b2a96bc23e74042e696177c781caed1d9c99d03db62b20545 |
| `internal/condition/comp_cond.go` | b6cbae2073c0fe03cebe554a5d3f2be84be7042ac5b4cb023177121c0c515847 | fde05878c6387bdb3b183f2f4d1900601a45217a0c0aeeafd5db95b6d8fe0769 |
| `internal/condition/condition.go` | 05ed1a4f6d64ae5e181b35b12a641babb43e0a3e5d8bb06cf60dcaf57dcb797c | b6044e636d9dba5c90ed61f47baf826ff3ebb7747dfd7579896839928ef4e182 |
| `internal/condition/const_cond.go` | cb3e0f4167a94f5ee1dae854858bcfdc450d2591e5f14f3bdc47c1942a916468 | 6b1555227b2ec0f52fb94bb2e7a3aa2a1476fb79ecaafe9c1cabb03e0fd43920 |
| `internal/condition/elem_match_cond.go` | 26da835959c5ff01448e0e953dd13f5219df89a604f7b839134272c57ecdb073 | c02b5825facf4cfbb28b6fbcb325b115dc8fd5ed92079288374a8ce0dc61d91e |
| `internal/condition/exists_cond.go` | d9812e31a426473fd577812a1e6568e3500e797d3c6cea71989c2374919f7d3e | e54613a41908d06a73bbc35d9b09e0ce4abe105d698563ca26ad74ce9ae5bd3d |
| `internal/condition/field_cond.go` | 84129b82a60ca44ab821fe536a896ffc9884fec727d327d9197c7c247c34982c | 601a378a58d074f34824763aca619efd9990e37258aacb0f3e83e1d87d6827fd |
| `internal/condition/in_cond.go` | 74dbb8aac8799f5985bfc341f527183a6d3a96d009e32323a6996b7abcdd62af | 7936a5735bcdb59600329449069db52c66c5b5b13d32ac75e74edde7912b0123 |
| `internal/condition/in_group_cond.go` | 2e55831da761e86ef27d252083895a81fc262e09016d02b87f020eb767b39a30 | 6d949191c6e26b0beb3390d84673790176b2ae02ef5121dba95b311f2b2063ed |
| `internal/condition/logic_cond.go` | 4268dddf0c7e84d4eff5418ff04952babff157e472795f86c7197b573d89a492 | 44cfbbf6b93d4f52fa6c51350b1bbe55b4d6bf9f042f51293766c162388f1da8 |
| `internal/condition/marshal.go` | 5bd47eefafd3bf9d3bc3fc9bea1c7823115da305b03ce90f3a0bbaa4b47d5a4e | 28231ac92a4d4ecbe858de5b9b7032bb5bd1aa12478f3a5c80a40401c4714c58 |
| `internal/condition/operator.go` | f87eee21a2b2084d29150dd050eb468538f38b150439baa0070f8f4329c4b287 | = |
| `internal/condition/regex_cond.go` | b04b1921750d873e9e624249dd916cd7ad7fef7dd3544ba6ab2334063dd03fd4 | f088f68326df743a64f859624ce04c5cadcbfea4c852131cb72ca88231c14d07 |
| `internal/condition/saved_group_cond.go` | df818b0e3973c8d5e2f2c7daaeaea0cf2d3cc4578d0b0d792f8321693a5237f9 | 1b37f4171f165a7e02471ee114b131b228975c92a5285d9304a825d3d7a17bfa |
| `internal/condition/saved_groups.go` | bac596ef070522881d0bf5844b59d7023a791c61bca4e8b2b95a7a4e3294acae | deb014ffa0bec131826e732e24b512081ae5ec6509eda4dcc1b371dadf1d1f18 |
| `internal/condition/size_cond.go` | 821ab91399f3cb0970dec0f178aa9bb9c27fe4077af0ebce28742e2db7addea3 | 425855a1ec8b17b9375fbdaf47241feb73d68735cb552f53d4311498f0d06777 |
| `internal/condition/type_cond.go` | dd43049f593953572dbd6d110364abe7aa634b415a322f9c9899082341ab0b29 | 41e87ac207516b07427f56af7958febd0eb305d49264ed353d24b1cb88a478a3 |
| `internal/condition/utils.go` | 845fc87c3b2edb7bcc5eca33e738d851b923b537c7d369b8b7639ca275b12b7c | 88a746cd75e87694d034b39f8fdf803875a5f8036beb14ff676b965de3fa6e82 |
| `internal/condition/value_cond.go` | 326f00c195d59e04a96a45a4638bcf0933dab419eae219bfe39dcc3a9ccdce6a | d5e1210bb5044e51bbf090eb7d7c9f91273e14c1f75316aad02a5be2a6162321 |
| `internal/condition/version_cond.go` | ba66217c04c0353ece997c99a0979b730330c02c0fc54454c0c337e5b3dd3ce0 | c1675ff5ac95bd891092c73aac8aa4b99d0d5c9a3cb163002aaab7701a50fbb0 |
| `internal/value/arr.go` | c4e4272917f027a8406ca34d366eb5d9b663ade00f10442055cb6e9726701f85 | = |
| `internal/value/bool.go` | 1604b1ff7c6573cba8be040778ac731788ae77705285e96cf340cdcca3ff3909 | = |
| `internal/value/null.go` | ba5fddfa0f54bb9a4ade9f2bc1d2772b595cccf830ea0493b393209fe38b6c35 | = |
| `internal/value/num.go` | 957c859d781981b8f996d26bb2916604fb1822d1001abec833bf632aa44f5a78 | = |
| `internal/value/obj.go` | 58e787dc90a96fa7e9d8133f870ce21c9f3327f0113dd4a3ce3051f0ac39bc25 | = |
| `internal/value/path.go` | d2a24a5803002e141431cb2faf19511334e49b0b65c821b6407b5a0fb7778ed6 | = |
| `internal/value/str.go` | 79e2479db9dbf67f43224f2a3d0131af426afbb383f84711977e39af635cb6eb | = |
| `internal/value/truthy.go` | 62a7d57b154f049ab23cc9476adf8b8b10bb4b169dc7cd913537dd4cd899c885 | = |
| `internal/value/value.go` | 39bc322080d888cb3db956b9ba166c6fefd7759755dcfbcabe914882add9f3c6 | = |
| `meta.go` | 284d34b5cc773fd85f2010740cd57849a1740caf3cf79dd14d01b77d4263f2c5 | = |
| `namespace.go` | e99615101c65fa006f5653c35bc0b9b5300d43b551169b4ecea8a4b74ca55145 | = |
| `parent_condition.go` | 8ca34ec7cfe374b702233aabbf3e4cea646183c86222b1e95e1a17ba34278c3b | f37961dceeee2d419eca12f4b56149fa8e58ebd27f8586ceaa3c3a6fe2dc38ec |
| `plugin.go` | b1cdbf591c2ca61576399c5f87033b6a80e7aa07c77f3fccd90ab07bf7fb67d2 | = |
| `stack.go` | 922e50a7b236d7e7bc5088db2e1a137283e973705a88bb8145e515987ae25fce | = |
| `sticky_bucket.go` | 932fe38367f7a5f26e45f58171d8eb41621695d5a2eaf219f2811dd1b6aff0c2 | = |
| `subscribe.go` | acf9e75c22364610b9d7649a8aa106cf8e67be04a7caa3d68740f55e8f1e76bb | = |
| `tracking_plugin.go` | b824fb2ec269d1c0c36777b0fdac6392514b20e0a42625bc3871259872ac0d7d | 5ef83b963359d779023200a3a3ec4f60b6222df6c35a36eeac88ce8d7a4f46c1 |
| `tracking.go` | f2cdd9244f28893e2928a012f034ee81fee0fe294c7c745c95512df3d0257fce | = |
| `url_target.go` | 76fe6aee4466ca683f61480f779e4e4844b588af0f40f098c6288dee3705d753 | = |
| `util.go` | c6024d21db5acf25c47e75cfad2273c06cf06ddba4918d603d7d2b984d2d24ac | = |

## Re-vendor

```sh
sdks/flags-go/scripts/vendor-growthbook.sh v0.6.0
cd sdks/flags-go && gofmt -l . && go vet ./... && go test -race -count=1 ./...
```

The script downloads the module into a scratch module cache, copies and rewrites the files, and rewrites this file. A new version needs its `h1:` hash checked (the script pins the hash of v0.6.0 only) and the conformance cases re-run.
