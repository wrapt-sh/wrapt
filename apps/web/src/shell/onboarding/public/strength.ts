/**
 * The password hint and the server's refusals. They live with the questions of setup, which the
 * desktop app bundles without the rest of the web app (ADR-0130 section 3).
 */
export {
  passwordProblemMessage,
  strengthOf,
  type Strength,
  type StrengthLevel,
} from '@/shell/setup/plan/strength';
