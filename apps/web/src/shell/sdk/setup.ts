/**
 * What a module's setup is drawn with (`ModuleManifest.setup`, PRD-15 section 5.5). Its own entry,
 * apart from `@/shell/sdk`: it brings the setup's styles, which nothing else needs, so import it
 * from the lazily loaded `Setup` component only.
 */
export { SetupFrame, type SetupFrameProps, type SetupStep } from '../plugin-setup/SetupFrame';
export {
  SetupActions,
  SetupCheck,
  SetupChecks,
  SetupCode,
  SetupHead,
  SetupPanel,
  SetupRow,
  SetupSelect,
  SetupState,
} from '../plugin-setup/parts';
export {
  AnalyticsGate,
  type AnalyticsGateProps,
  type AnalyticsPart,
} from '../plugin-setup/AnalyticsGate';
export { useAccessStep, type AccessStepProps } from '../plugin-setup/use-access-step';
export { StripeStep, useStripeState, type StripeStepProps } from '../plugin-setup/StripeStep';
export { CardChoices, type CardChoice } from '../setup/look/choices';
export {
  CopyButton,
  Field,
  IconBox,
  Info,
  Label,
  Line,
  OutLink,
  Pill,
  Soft,
} from '../setup/look/parts';
