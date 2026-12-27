import {
  PORTABLE_FORMAT,
  PORTABLE_VERSION,
  type PortableBoard,
  type PortableItem,
} from '@wrapt/board-engine';

/*
 * The items of the built-in board templates for the Boards mock (BD4 T7). They are hand-copied
 * from `crates/modules/boards/impl/templates/*.json` (the backend owns the real content; these
 * copies only let `pnpm dev:mock`, the visual job and e2e open a board made from a template).
 * `boards-templates.test.ts` counts the items per template against the backend numbers so the
 * copies cannot drift unnoticed. Fictional text only. The JSON sits in template literals so the
 * formatter leaves it alone.
 */

/** The copies leave out the fields at their default; the portable format requires them. */
const parse = (items: string): PortableBoard => ({
  format: PORTABLE_FORMAT,
  version: PORTABLE_VERSION,
  items: (JSON.parse(items) as Partial<PortableItem>[]).map(
    (item) => ({ r: 0, s: {}, d: {}, text: '', ...item }) as PortableItem,
  ),
});

const RETRO = parse(`[
  {"id":"rt0000000001","t":"text","x":0,"y":-140,"w":900,"h":80,"z":"a01","text":"Sprint retrospective","s":{"fs":"xl"}},
  {"id":"rt0000000002","t":"frame","x":0,"y":0,"w":540,"h":700,"z":"a02","d":{"title":"Start"},"pr":"a01","s":{"fill":"grey"}},
  {"id":"rt0000000003","t":"sticky","x":30,"y":80,"w":160,"h":140,"z":"a03","text":"Pair on the flaky checkout test","p":"rt0000000002","s":{"fill":"green"}},
  {"id":"rt0000000004","t":"sticky","x":280,"y":80,"w":160,"h":140,"z":"a04","text":"Share demo notes the day before","p":"rt0000000002","s":{"fill":"green"}},
  {"id":"rt0000000005","t":"sticky","x":30,"y":260,"w":160,"h":140,"z":"a05","text":"Try a shared sprint goal","p":"rt0000000002","s":{"fill":"green"}},
  {"id":"rt0000000006","t":"frame","x":600,"y":0,"w":540,"h":700,"z":"a06","d":{"title":"Stop"},"pr":"a02","s":{"fill":"grey"}},
  {"id":"rt0000000007","t":"sticky","x":30,"y":80,"w":160,"h":140,"z":"a07","text":"Pinging the whole channel for small questions","p":"rt0000000006","s":{"fill":"red"}},
  {"id":"rt0000000008","t":"sticky","x":280,"y":80,"w":160,"h":140,"z":"a08","text":"Starting work without a ticket","p":"rt0000000006","s":{"fill":"red"}},
  {"id":"rt0000000009","t":"sticky","x":30,"y":260,"w":160,"h":140,"z":"a09","text":"Skipping the review checklist","p":"rt0000000006","s":{"fill":"red"}},
  {"id":"rt0000000010","t":"frame","x":1200,"y":0,"w":540,"h":700,"z":"a10","d":{"title":"Continue"},"pr":"a03","s":{"fill":"grey"}},
  {"id":"rt0000000011","t":"sticky","x":30,"y":80,"w":160,"h":140,"z":"a11","text":"Friday demo call","p":"rt0000000010","s":{"fill":"blue"}},
  {"id":"rt0000000012","t":"sticky","x":280,"y":80,"w":160,"h":140,"z":"a12","text":"Short design reviews","p":"rt0000000010","s":{"fill":"blue"}},
  {"id":"rt0000000013","t":"sticky","x":30,"y":260,"w":160,"h":140,"z":"a13","text":"Writing decisions down","p":"rt0000000010","s":{"fill":"blue"}}
]`);

const KANBAN = parse(`[
  {"id":"kb0000000001","t":"frame","x":0,"y":0,"w":440,"h":820,"z":"a01","d":{"title":"Backlog"},"pr":"a01","s":{"fill":"grey"}},
  {"id":"kb0000000002","t":"card","x":30,"y":80,"w":380,"h":180,"z":"a02","p":"kb0000000001","d":{"title":"Draft onboarding checklist","body":"Collect what a new teammate needs in week one."}},
  {"id":"kb0000000003","t":"card","x":30,"y":290,"w":380,"h":180,"z":"a03","p":"kb0000000001","d":{"title":"Review pricing copy","body":"Check the plan names against the latest sheet."}},
  {"id":"kb0000000004","t":"card","x":30,"y":500,"w":380,"h":180,"z":"a04","p":"kb0000000001","d":{"title":"Plan the offsite","body":"Pick dates and a venue shortlist."}},
  {"id":"kb0000000005","t":"frame","x":480,"y":0,"w":440,"h":820,"z":"a05","d":{"title":"Doing"},"pr":"a02","s":{"fill":"grey"}},
  {"id":"kb0000000006","t":"card","x":30,"y":80,"w":380,"h":180,"z":"a06","p":"kb0000000005","d":{"title":"Update the help center","body":"Refresh the screenshots of the settings page."}},
  {"id":"kb0000000007","t":"card","x":30,"y":290,"w":380,"h":180,"z":"a07","p":"kb0000000005","d":{"title":"Fix the export bug","body":"Large boards time out when exporting."}},
  {"id":"kb0000000008","t":"frame","x":960,"y":0,"w":440,"h":820,"z":"a08","d":{"title":"Review"},"pr":"a03","s":{"fill":"grey"}},
  {"id":"kb0000000009","t":"card","x":30,"y":80,"w":380,"h":180,"z":"a09","p":"kb0000000008","d":{"title":"Weekly metrics note","body":"Waiting for a second pair of eyes."}},
  {"id":"kb0000000010","t":"frame","x":1440,"y":0,"w":440,"h":820,"z":"a10","d":{"title":"Done"},"pr":"a04","s":{"fill":"grey"}},
  {"id":"kb0000000011","t":"card","x":30,"y":80,"w":380,"h":180,"z":"a11","p":"kb0000000010","d":{"title":"Set up the shared calendar","body":"Everyone has access now."}}
]`);

const STORYMAP = parse(`[
  {"id":"sm0000000001","t":"text","x":0,"y":-140,"w":900,"h":80,"z":"a01","text":"Customer onboarding","s":{"fs":"xl"}},
  {"id":"sm0000000002","t":"sticky","x":0,"y":0,"w":340,"h":140,"z":"a02","text":"Sign up","s":{"fill":"orange"}},
  {"id":"sm0000000003","t":"sticky","x":380,"y":0,"w":340,"h":140,"z":"a03","text":"Set up the workspace","s":{"fill":"orange"}},
  {"id":"sm0000000004","t":"sticky","x":760,"y":0,"w":340,"h":140,"z":"a04","text":"Invite the team","s":{"fill":"orange"}},
  {"id":"sm0000000005","t":"sticky","x":1140,"y":0,"w":340,"h":140,"z":"a05","text":"Start the first project","s":{"fill":"orange"}},
  {"id":"sm0000000006","t":"frame","x":-30,"y":220,"w":1560,"h":500,"z":"a06","d":{"title":"Release 1"},"pr":"a01","s":{"fill":"grey"}},
  {"id":"sm0000000007","t":"sticky","x":30,"y":70,"w":340,"h":140,"z":"a07","text":"Email sign-up","p":"sm0000000006","s":{"fill":"yellow"}},
  {"id":"sm0000000008","t":"sticky","x":30,"y":270,"w":340,"h":140,"z":"a08","text":"Confirm the address","p":"sm0000000006","s":{"fill":"yellow"}},
  {"id":"sm0000000009","t":"sticky","x":410,"y":70,"w":340,"h":140,"z":"a09","text":"Name the workspace","p":"sm0000000006","s":{"fill":"yellow"}},
  {"id":"sm0000000010","t":"sticky","x":410,"y":270,"w":340,"h":140,"z":"a10","text":"Pick a time zone","p":"sm0000000006","s":{"fill":"yellow"}},
  {"id":"sm0000000011","t":"sticky","x":790,"y":70,"w":340,"h":140,"z":"a11","text":"Invite by email","p":"sm0000000006","s":{"fill":"yellow"}},
  {"id":"sm0000000012","t":"sticky","x":1170,"y":70,"w":340,"h":140,"z":"a12","text":"Create a project","p":"sm0000000006","s":{"fill":"yellow"}},
  {"id":"sm0000000013","t":"frame","x":-30,"y":780,"w":1560,"h":500,"z":"a13","d":{"title":"Release 2"},"pr":"a02","s":{"fill":"grey"}},
  {"id":"sm0000000014","t":"sticky","x":30,"y":70,"w":340,"h":140,"z":"a14","text":"Single sign-on","p":"sm0000000013","s":{"fill":"yellow"}},
  {"id":"sm0000000015","t":"sticky","x":410,"y":70,"w":340,"h":140,"z":"a15","text":"Import sample data","p":"sm0000000013","s":{"fill":"yellow"}},
  {"id":"sm0000000016","t":"sticky","x":790,"y":70,"w":340,"h":140,"z":"a16","text":"Invite from a list","p":"sm0000000013","s":{"fill":"yellow"}},
  {"id":"sm0000000017","t":"sticky","x":790,"y":270,"w":340,"h":140,"z":"a17","text":"Set roles","p":"sm0000000013","s":{"fill":"yellow"}},
  {"id":"sm0000000018","t":"sticky","x":1170,"y":70,"w":340,"h":140,"z":"a18","text":"Start from a template","p":"sm0000000013","s":{"fill":"yellow"}}
]`);

const FLOW = parse(`[
  {"id":"fl0000000001","t":"text","x":0,"y":-140,"w":700,"h":80,"z":"a01","text":"Handle a support request","s":{"fs":"xl"}},
  {"id":"fl0000000002","t":"shape","x":0,"y":0,"w":200,"h":100,"z":"a02","text":"Request arrives","s":{"shape":"ellipse","fill":"green"}},
  {"id":"fl0000000003","t":"shape","x":0,"y":200,"w":200,"h":100,"z":"a03","text":"Read and tag it","s":{"shape":"rect","fill":"white"}},
  {"id":"fl0000000004","t":"shape","x":0,"y":400,"w":200,"h":140,"z":"a04","text":"Can we answer now?","s":{"shape":"diamond","fill":"yellow"}},
  {"id":"fl0000000005","t":"shape","x":320,"y":420,"w":200,"h":100,"z":"a05","text":"Reply with the answer","s":{"shape":"rect","fill":"white"}},
  {"id":"fl0000000006","t":"shape","x":-320,"y":420,"w":200,"h":100,"z":"a06","text":"Ask the owning team","s":{"shape":"rect","fill":"white"}},
  {"id":"fl0000000007","t":"shape","x":320,"y":640,"w":200,"h":100,"z":"a07","text":"Close the request","s":{"shape":"ellipse","fill":"red"}},
  {"id":"fl0000000008","t":"connector","x":0,"y":0,"w":0,"h":0,"z":"a08","c":{"a":{"i":"fl0000000002","s":"b","o":0.5,"pt":[100,100]},"b":{"i":"fl0000000003","s":"t","o":0.5,"pt":[100,200]},"shape":"elbow","bh":"arrow"}},
  {"id":"fl0000000009","t":"connector","x":0,"y":0,"w":0,"h":0,"z":"a09","c":{"a":{"i":"fl0000000003","s":"b","o":0.5,"pt":[100,300]},"b":{"i":"fl0000000004","s":"t","o":0.5,"pt":[100,400]},"shape":"elbow","bh":"arrow"}},
  {"id":"fl0000000010","t":"connector","x":0,"y":0,"w":0,"h":0,"z":"a10","c":{"a":{"i":"fl0000000004","s":"r","o":0.5,"pt":[200,470]},"b":{"i":"fl0000000005","s":"l","o":0.5,"pt":[320,470]},"shape":"elbow","bh":"arrow","lb":"yes"}},
  {"id":"fl0000000011","t":"connector","x":0,"y":0,"w":0,"h":0,"z":"a11","c":{"a":{"i":"fl0000000004","s":"l","o":0.5,"pt":[0,470]},"b":{"i":"fl0000000006","s":"r","o":0.5,"pt":[-120,470]},"shape":"elbow","bh":"arrow","lb":"no"}},
  {"id":"fl0000000012","t":"connector","x":0,"y":0,"w":0,"h":0,"z":"a12","c":{"a":{"i":"fl0000000005","s":"b","o":0.5,"pt":[420,520]},"b":{"i":"fl0000000007","s":"t","o":0.5,"pt":[420,640]},"shape":"elbow","bh":"arrow"}}
]`);

const BRAINSTORM = parse(`[
  {"id":"bs0000000001","t":"shape","x":-200,"y":-100,"w":400,"h":200,"z":"a01","text":"How might we make weekly planning faster?","s":{"shape":"ellipse","fill":"blue"}},
  {"id":"bs0000000002","t":"sticky","x":-700,"y":-420,"w":220,"h":160,"z":"a02","text":"Agenda ready the day before","s":{"fill":"yellow"}},
  {"id":"bs0000000003","t":"sticky","x":-100,"y":-520,"w":220,"h":160,"z":"a03","text":"One shared sheet for all teams","s":{"fill":"pink"}},
  {"id":"bs0000000004","t":"sticky","x":500,"y":-420,"w":220,"h":160,"z":"a04","text":"Ten minutes per topic","s":{"fill":"green"}},
  {"id":"bs0000000005","t":"sticky","x":-800,"y":-60,"w":220,"h":160,"z":"a05","text":"Skip status updates","s":{"fill":"orange"}},
  {"id":"bs0000000006","t":"sticky","x":550,"y":-60,"w":220,"h":160,"z":"a06","text":"Rotate the facilitator","s":{"fill":"yellow"}},
  {"id":"bs0000000007","t":"sticky","x":-700,"y":300,"w":220,"h":160,"z":"a07","text":"Record the decisions","s":{"fill":"pink"}},
  {"id":"bs0000000008","t":"sticky","x":-100,"y":380,"w":220,"h":160,"z":"a08","text":"Async voting before the call","s":{"fill":"green"}},
  {"id":"bs0000000009","t":"sticky","x":500,"y":300,"w":220,"h":160,"z":"a09","text":"A standing parking lot","s":{"fill":"orange"}}
]`);

const SWOT = parse(`[
  {"id":"sw0000000001","t":"text","x":0,"y":-140,"w":900,"h":80,"z":"a01","text":"SWOT: our note-taking app","s":{"fs":"xl"}},
  {"id":"sw0000000002","t":"frame","x":0,"y":0,"w":560,"h":520,"z":"a02","d":{"title":"Strengths"},"pr":"a01","s":{"fill":"grey"}},
  {"id":"sw0000000003","t":"sticky","x":30,"y":80,"w":160,"h":140,"z":"a03","text":"Fast, simple onboarding","p":"sw0000000002","s":{"fill":"green"}},
  {"id":"sw0000000004","t":"sticky","x":230,"y":80,"w":160,"h":140,"z":"a04","text":"Loyal early customers","p":"sw0000000002","s":{"fill":"green"}},
  {"id":"sw0000000005","t":"sticky","x":30,"y":260,"w":160,"h":140,"z":"a05","text":"A small team that ships weekly","p":"sw0000000002","s":{"fill":"green"}},
  {"id":"sw0000000006","t":"sticky","x":230,"y":260,"w":160,"h":140,"z":"a06","text":"Clear, flat pricing","p":"sw0000000002","s":{"fill":"green"}},
  {"id":"sw0000000007","t":"frame","x":600,"y":0,"w":560,"h":520,"z":"a07","d":{"title":"Weaknesses"},"pr":"a02","s":{"fill":"grey"}},
  {"id":"sw0000000008","t":"sticky","x":30,"y":80,"w":160,"h":140,"z":"a08","text":"No mobile app yet","p":"sw0000000007","s":{"fill":"red"}},
  {"id":"sw0000000009","t":"sticky","x":230,"y":80,"w":160,"h":140,"z":"a09","text":"Thin documentation","p":"sw0000000007","s":{"fill":"red"}},
  {"id":"sw0000000010","t":"sticky","x":30,"y":260,"w":160,"h":140,"z":"a10","text":"Only one person knows billing","p":"sw0000000007","s":{"fill":"red"}},
  {"id":"sw0000000011","t":"sticky","x":230,"y":260,"w":160,"h":140,"z":"a11","text":"Few integrations","p":"sw0000000007","s":{"fill":"red"}},
  {"id":"sw0000000012","t":"frame","x":0,"y":560,"w":560,"h":520,"z":"a12","d":{"title":"Opportunities"},"pr":"a03","s":{"fill":"grey"}},
  {"id":"sw0000000013","t":"sticky","x":30,"y":80,"w":160,"h":140,"z":"a13","text":"Teams leaving older tools","p":"sw0000000012","s":{"fill":"blue"}},
  {"id":"sw0000000014","t":"sticky","x":230,"y":80,"w":160,"h":140,"z":"a14","text":"Partner marketplaces","p":"sw0000000012","s":{"fill":"blue"}},
  {"id":"sw0000000015","t":"sticky","x":30,"y":260,"w":160,"h":140,"z":"a15","text":"A shared template library","p":"sw0000000012","s":{"fill":"blue"}},
  {"id":"sw0000000016","t":"sticky","x":230,"y":260,"w":160,"h":140,"z":"a16","text":"Yearly plans","p":"sw0000000012","s":{"fill":"blue"}},
  {"id":"sw0000000017","t":"frame","x":600,"y":560,"w":560,"h":520,"z":"a17","d":{"title":"Threats"},"pr":"a04","s":{"fill":"grey"}},
  {"id":"sw0000000018","t":"sticky","x":30,"y":80,"w":160,"h":140,"z":"a18","text":"Large vendors cutting prices","p":"sw0000000017","s":{"fill":"yellow"}},
  {"id":"sw0000000019","t":"sticky","x":230,"y":80,"w":160,"h":140,"z":"a19","text":"Changing privacy rules","p":"sw0000000017","s":{"fill":"yellow"}},
  {"id":"sw0000000020","t":"sticky","x":30,"y":260,"w":160,"h":140,"z":"a20","text":"Key people leaving","p":"sw0000000017","s":{"fill":"yellow"}},
  {"id":"sw0000000021","t":"sticky","x":230,"y":260,"w":160,"h":140,"z":"a21","text":"A slow hiring market","p":"sw0000000017","s":{"fill":"yellow"}}
]`);

const JOURNEY = parse(`[
  {"id":"cj0000000001","t":"text","x":0,"y":-140,"w":1200,"h":80,"z":"a01","text":"Customer journey: a new team signs up","s":{"fs":"xl"}},
  {"id":"cj0000000002","t":"frame","x":0,"y":0,"w":340,"h":760,"z":"a02","d":{"title":"Discover"},"pr":"a01","s":{"fill":"grey"}},
  {"id":"cj0000000003","t":"sticky","x":30,"y":100,"w":280,"h":180,"z":"a03","text":"Touchpoint: a search result and the pricing page","p":"cj0000000002","s":{"fill":"blue"}},
  {"id":"cj0000000004","t":"sticky","x":30,"y":320,"w":280,"h":180,"z":"a04","text":"Feeling: curious, a little unsure","p":"cj0000000002","s":{"fill":"yellow"}},
  {"id":"cj0000000005","t":"sticky","x":30,"y":540,"w":280,"h":180,"z":"a05","text":"Pain: hard to compare plans","p":"cj0000000002","s":{"fill":"red"}},
  {"id":"cj0000000006","t":"frame","x":380,"y":0,"w":340,"h":760,"z":"a06","d":{"title":"Sign up"},"pr":"a02","s":{"fill":"grey"}},
  {"id":"cj0000000007","t":"sticky","x":30,"y":100,"w":280,"h":180,"z":"a07","text":"Touchpoint: the sign-up form and a welcome email","p":"cj0000000006","s":{"fill":"blue"}},
  {"id":"cj0000000008","t":"sticky","x":30,"y":320,"w":280,"h":180,"z":"a08","text":"Feeling: hopeful, wants it quick","p":"cj0000000006","s":{"fill":"yellow"}},
  {"id":"cj0000000009","t":"sticky","x":30,"y":540,"w":280,"h":180,"z":"a09","text":"Pain: too many fields on the form","p":"cj0000000006","s":{"fill":"red"}},
  {"id":"cj0000000010","t":"frame","x":760,"y":0,"w":340,"h":760,"z":"a10","d":{"title":"First use"},"pr":"a03","s":{"fill":"grey"}},
  {"id":"cj0000000011","t":"sticky","x":30,"y":100,"w":280,"h":180,"z":"a11","text":"Touchpoint: the empty workspace and a short tour","p":"cj0000000010","s":{"fill":"blue"}},
  {"id":"cj0000000012","t":"sticky","x":30,"y":320,"w":280,"h":180,"z":"a12","text":"Feeling: excited, then lost","p":"cj0000000010","s":{"fill":"yellow"}},
  {"id":"cj0000000013","t":"sticky","x":30,"y":540,"w":280,"h":180,"z":"a13","text":"Pain: no sample data to try","p":"cj0000000010","s":{"fill":"red"}},
  {"id":"cj0000000014","t":"frame","x":1140,"y":0,"w":340,"h":760,"z":"a14","d":{"title":"Get help"},"pr":"a04","s":{"fill":"grey"}},
  {"id":"cj0000000015","t":"sticky","x":30,"y":100,"w":280,"h":180,"z":"a15","text":"Touchpoint: chat and the help center","p":"cj0000000014","s":{"fill":"blue"}},
  {"id":"cj0000000016","t":"sticky","x":30,"y":320,"w":280,"h":180,"z":"a16","text":"Feeling: impatient","p":"cj0000000014","s":{"fill":"yellow"}},
  {"id":"cj0000000017","t":"sticky","x":30,"y":540,"w":280,"h":180,"z":"a17","text":"Pain: answers take a day","p":"cj0000000014","s":{"fill":"red"}},
  {"id":"cj0000000018","t":"frame","x":1520,"y":0,"w":340,"h":760,"z":"a18","d":{"title":"Renew"},"pr":"a05","s":{"fill":"grey"}},
  {"id":"cj0000000019","t":"sticky","x":30,"y":100,"w":280,"h":180,"z":"a19","text":"Touchpoint: the renewal reminder email","p":"cj0000000018","s":{"fill":"blue"}},
  {"id":"cj0000000020","t":"sticky","x":30,"y":320,"w":280,"h":180,"z":"a20","text":"Feeling: confident if it saved time","p":"cj0000000018","s":{"fill":"yellow"}},
  {"id":"cj0000000021","t":"sticky","x":30,"y":540,"w":280,"h":180,"z":"a21","text":"Pain: unclear what the team used","p":"cj0000000018","s":{"fill":"red"}},
  {"id":"cj0000000022","t":"connector","x":0,"y":0,"w":0,"h":0,"z":"a22","c":{"a":{"i":"cj0000000003","s":"r","o":0.5,"pt":[310,190]},"b":{"i":"cj0000000007","s":"l","o":0.5,"pt":[410,190]},"shape":"elbow","bh":"arrow"}},
  {"id":"cj0000000023","t":"connector","x":0,"y":0,"w":0,"h":0,"z":"a23","c":{"a":{"i":"cj0000000007","s":"r","o":0.5,"pt":[690,190]},"b":{"i":"cj0000000011","s":"l","o":0.5,"pt":[790,190]},"shape":"elbow","bh":"arrow"}},
  {"id":"cj0000000024","t":"connector","x":0,"y":0,"w":0,"h":0,"z":"a24","c":{"a":{"i":"cj0000000011","s":"r","o":0.5,"pt":[1070,190]},"b":{"i":"cj0000000015","s":"l","o":0.5,"pt":[1170,190]},"shape":"elbow","bh":"arrow"}},
  {"id":"cj0000000025","t":"connector","x":0,"y":0,"w":0,"h":0,"z":"a25","c":{"a":{"i":"cj0000000015","s":"r","o":0.5,"pt":[1450,190]},"b":{"i":"cj0000000019","s":"l","o":0.5,"pt":[1550,190]},"shape":"elbow","bh":"arrow"}}
]`);

const PRIORITISATION = parse(`[
  {"id":"pq0000000001","t":"text","x":0,"y":-140,"w":900,"h":80,"z":"a01","text":"Prioritise: impact against effort","s":{"fs":"xl"}},
  {"id":"pq0000000002","t":"text","x":-320,"y":0,"w":280,"h":80,"z":"a02","text":"High impact"},
  {"id":"pq0000000003","t":"text","x":-320,"y":460,"w":280,"h":80,"z":"a03","text":"Low impact"},
  {"id":"pq0000000004","t":"text","x":0,"y":900,"w":520,"h":80,"z":"a04","text":"Low effort"},
  {"id":"pq0000000005","t":"text","x":560,"y":900,"w":520,"h":80,"z":"a05","text":"High effort"},
  {"id":"pq0000000006","t":"frame","x":0,"y":0,"w":520,"h":420,"z":"a06","d":{"title":"Quick wins"},"pr":"a01","s":{"fill":"grey"}},
  {"id":"pq0000000007","t":"sticky","x":30,"y":80,"w":150,"h":140,"z":"a07","text":"Keyboard shortcuts cheat sheet","p":"pq0000000006","s":{"fill":"green"}},
  {"id":"pq0000000008","t":"sticky","x":190,"y":80,"w":150,"h":140,"z":"a08","text":"Fix the empty-state wording","p":"pq0000000006","s":{"fill":"green"}},
  {"id":"pq0000000009","t":"sticky","x":350,"y":80,"w":150,"h":140,"z":"a09","text":"A CSV export button","p":"pq0000000006","s":{"fill":"green"}},
  {"id":"pq0000000010","t":"frame","x":560,"y":0,"w":520,"h":420,"z":"a10","d":{"title":"Big bets"},"pr":"a02","s":{"fill":"grey"}},
  {"id":"pq0000000011","t":"sticky","x":30,"y":80,"w":150,"h":140,"z":"a11","text":"A mobile app","p":"pq0000000010","s":{"fill":"blue"}},
  {"id":"pq0000000012","t":"sticky","x":190,"y":80,"w":150,"h":140,"z":"a12","text":"Offline mode","p":"pq0000000010","s":{"fill":"blue"}},
  {"id":"pq0000000013","t":"sticky","x":350,"y":80,"w":150,"h":140,"z":"a13","text":"A public API","p":"pq0000000010","s":{"fill":"blue"}},
  {"id":"pq0000000014","t":"frame","x":0,"y":460,"w":520,"h":420,"z":"a14","d":{"title":"Fill-ins"},"pr":"a03","s":{"fill":"grey"}},
  {"id":"pq0000000015","t":"sticky","x":30,"y":80,"w":150,"h":140,"z":"a15","text":"Polish the dark theme","p":"pq0000000014","s":{"fill":"yellow"}},
  {"id":"pq0000000016","t":"sticky","x":190,"y":80,"w":150,"h":140,"z":"a16","text":"New avatar colors","p":"pq0000000014","s":{"fill":"yellow"}},
  {"id":"pq0000000017","t":"frame","x":560,"y":460,"w":520,"h":420,"z":"a17","d":{"title":"Time sinks"},"pr":"a04","s":{"fill":"grey"}},
  {"id":"pq0000000018","t":"sticky","x":30,"y":80,"w":150,"h":140,"z":"a18","text":"A custom report builder","p":"pq0000000017","s":{"fill":"red"}},
  {"id":"pq0000000019","t":"sticky","x":190,"y":80,"w":150,"h":140,"z":"a19","text":"Rewrite the importer","p":"pq0000000017","s":{"fill":"red"}}
]`);

const SPRINT = parse(`[
  {"id":"sp0000000001","t":"text","x":0,"y":-140,"w":1400,"h":80,"z":"a01","text":"Sprint goal: a calmer first-run experience","s":{"fs":"xl"}},
  {"id":"sp0000000002","t":"frame","x":0,"y":0,"w":440,"h":820,"z":"a02","d":{"title":"Backlog"},"pr":"a01","s":{"fill":"grey"}},
  {"id":"sp0000000003","t":"card","x":30,"y":80,"w":380,"h":180,"z":"a03","p":"sp0000000002","d":{"title":"Add sample data to new workspaces","body":"A starter board and a few notes to explore."}},
  {"id":"sp0000000004","t":"card","x":30,"y":290,"w":380,"h":180,"z":"a04","p":"sp0000000002","d":{"title":"Shorten the sign-up form","body":"Keep only email and team name."}},
  {"id":"sp0000000005","t":"card","x":30,"y":500,"w":380,"h":180,"z":"a05","p":"sp0000000002","d":{"title":"Write the week-one email","body":"Three tips and one link to the help center."}},
  {"id":"sp0000000006","t":"frame","x":480,"y":0,"w":440,"h":820,"z":"a06","d":{"title":"Sprint"},"pr":"a02","s":{"fill":"grey"}},
  {"id":"sp0000000007","t":"card","x":30,"y":80,"w":380,"h":180,"z":"a07","p":"sp0000000006","d":{"title":"Rework the welcome tour","body":"Three steps, skippable, never blocks the page."}},
  {"id":"sp0000000008","t":"card","x":30,"y":290,"w":380,"h":180,"z":"a08","p":"sp0000000006","d":{"title":"Track tour completion","body":"Count who finishes it and who skips it."}},
  {"id":"sp0000000009","t":"card","x":30,"y":500,"w":380,"h":180,"z":"a09","p":"sp0000000006","d":{"title":"Update the help center intro","body":"Match the new tour wording."}},
  {"id":"sp0000000010","t":"frame","x":960,"y":0,"w":440,"h":820,"z":"a10","d":{"title":"Doing"},"pr":"a03","s":{"fill":"grey"}},
  {"id":"sp0000000011","t":"card","x":30,"y":80,"w":380,"h":180,"z":"a11","p":"sp0000000010","d":{"title":"Draft the empty-state copy","body":"Friendly, short, one clear next step."}},
  {"id":"sp0000000012","t":"card","x":30,"y":290,"w":380,"h":180,"z":"a12","p":"sp0000000010","d":{"title":"Prototype the checklist","body":"Four items with progress."}},
  {"id":"sp0000000013","t":"frame","x":1440,"y":0,"w":440,"h":820,"z":"a13","d":{"title":"Done"},"pr":"a04","s":{"fill":"grey"}},
  {"id":"sp0000000014","t":"card","x":30,"y":80,"w":380,"h":180,"z":"a14","p":"sp0000000013","d":{"title":"Interview five new teams","body":"Notes are in the research folder."}},
  {"id":"sp0000000015","t":"card","x":30,"y":290,"w":380,"h":180,"z":"a15","p":"sp0000000013","d":{"title":"Audit the sign-up funnel","body":"Biggest drop is the second form page."}}
]`);

/** The portable document of a built-in template, by its id (`blank` has none). */
export const BUILTIN_TEMPLATE_DOCUMENTS: Readonly<Record<string, PortableBoard>> = {
  retro: RETRO,
  kanban: KANBAN,
  storymap: STORYMAP,
  flow: FLOW,
  brainstorm: BRAINSTORM,
  swot: SWOT,
  journey: JOURNEY,
  prioritisation: PRIORITISATION,
  sprint: SPRINT,
};
