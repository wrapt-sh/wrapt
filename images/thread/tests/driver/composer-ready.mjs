// The bottom input belongs below the rendered transcript. A historical prompt above a reply
// cannot count. Unicode trim includes Claude 2.1.304's NBSP (the CI-run-2 composer).
import { readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

export function composerReady(pane, agent = 'claude') {
  let lastContent = -1, candidate = -1;
  const glyph = agent === 'codex' ? '›' : '❯>';
  const prompt = new RegExp(`^[${glyph}](?:\\s|$)`);
  for (const [index, raw] of pane.split('\n').entries()) {
    const line = raw.replace(/\x1b\[[0-?]*[ -/]*[@-~]/g, '').trim()
      .replace(/^[│┃║]\s*/, '').replace(/\s*[│┃║]$/, '').trim();
    if (!line || /^[─━┌┐└┘╭╮╰╯├┤┬┴┼═+\-\s]+$/.test(line)) continue;
    // Codex 0.163.0 draws a provisional startup composer while `codex resume` loads. Keys typed
    // there can straddle the hand-off to the session view and be lost (image CI run 40282994668).
    if (agent === 'codex' && /^(?:Resuming|Forking) session…/.test(line)) return false;
    // Status rows are outside the transcript, beneath the composer.
    if (/^(?:[⏵⏸]|\? for shortcuts|\d+% context left)|shift\+tab to cycle/.test(line)) continue;
    // Codex 0.163.0's custom-model footer has no context percentage. Only the actual model /
    // reasoning / cwd status shape below a composer counts; later agent output must still block.
    if (agent === 'codex' && candidate >= 0 && /^.+ (?:none|minimal|low|medium|high|xhigh) · \/\S.*$/.test(line)) continue;
    if (prompt.test(line) && !line.includes('[[scenario:')) candidate = index;
    else lastContent = index;
  }
  return candidate >= 0 && candidate >= lastContent;
}
if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  process.exitCode = composerReady(readFileSync(0, 'utf8'), process.argv[2]) ? 0 : 1;
}
