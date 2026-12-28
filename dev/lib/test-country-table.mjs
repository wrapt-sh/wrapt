// Writes a country table for the end-to-end journeys: MaxMind's format, one network. Addresses of
// the documentation range 192.0.2.0/24 are in Germany, every other address is unknown. Its type
// starts like DB-IP's, whose table the server's image has; that file is not in the repository.
//   node dev/lib/test-country-table.mjs <file>
// Format: https://maxmind.github.io/MaxMind-DB/
import { writeFileSync } from 'node:fs';

const NETWORK = [192, 0, 2];
const PREFIX = NETWORK.length * 8;

/** A value of the data section; every size here is below 29, so a header is one or two bytes. */
const typed = (type, body, size = body.length) =>
  Buffer.concat([Buffer.from(type < 8 ? [(type << 5) | size] : [size, type - 7]), body]);
const text = (value) => typed(2, Buffer.from(value));
const number = (type, value) => {
  const bytes = [];
  for (let rest = value; rest > 0; rest = Math.floor(rest / 256)) bytes.unshift(rest % 256);
  return typed(type, Buffer.from(bytes));
};
const list = (items) => typed(11, Buffer.concat(items), items.length);
const map = (entries) =>
  typed(7, Buffer.concat(Object.entries(entries).flatMap(([k, v]) => [text(k), v])), Object.keys(entries).length);

// One node for each bit of the network: the bit's side leads on, the other side to "not found".
const tree = Buffer.alloc(PREFIX * 6);
for (let i = 0; i < PREFIX; i += 1) {
  const bit = (NETWORK[i >> 3] >> (7 - (i % 8))) & 1;
  const next = i + 1 < PREFIX ? i + 1 : PREFIX + 16; // After the last bit: the first record.
  tree.writeUIntBE(bit === 0 ? next : PREFIX, i * 6, 3);
  tree.writeUIntBE(bit === 1 ? next : PREFIX, i * 6 + 3, 3);
}

const [UINT16, UINT32, UINT64] = [5, 6, 9];
writeFileSync(
  process.argv[2],
  Buffer.concat([
    tree,
    Buffer.alloc(16),
    map({ country: map({ iso_code: text('DE') }) }),
    Buffer.from('\xAB\xCD\xEFMaxMind.com', 'latin1'),
    map({
      node_count: number(UINT32, PREFIX),
      record_size: number(UINT16, 24),
      ip_version: number(UINT16, 4),
      database_type: text('DBIP-Country-Lite'),
      languages: list([text('en')]),
      binary_format_major_version: number(UINT16, 2),
      binary_format_minor_version: number(UINT16, 0),
      build_epoch: number(UINT64, 1_700_000_000),
      description: map({ en: text('Wrapt test table') }),
    }),
  ]),
);
