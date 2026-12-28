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
  useAnalyticsAddress,
  type AnalyticsAddress,
  type AnalyticsGateProps,
  type AnalyticsPart,
} from '../plugin-setup/AnalyticsGate';
export { ConnectPanel, type ConnectPanelProps } from '../plugin-setup/ConnectPanel';
export { CONSENT_CALL } from '../plugin-setup/forwarding';
export { hostOf } from '../plugin-setup/address';
export { sinceText } from '../plugin-setup/since';
export { noteStarted, startedSetup } from '../plugin-setup/started';
export {
  asksFirst,
  mainHostOf,
  propertyProblem,
  type NewProperty,
  type PolicyBody,
  type SetupProperty,
} from '../plugin-setup/property';
export { useSetupProperty, type SetupPropertyState } from '../plugin-setup/use-setup-property';
export { useAccessStep, type AccessStepProps } from '../plugin-setup/use-access-step';
export { StripeStep, useStripeState, type StripeStepProps } from '../plugin-setup/StripeStep';
export { CardChoices, Options, type CardChoice, type OptionChoice } from '../setup/look/choices';
export {
  Command,
  CopyButton,
  Field,
  IconBox,
  Info,
  Label,
  Line,
  Problem,
  OutLink,
  Pill,
  Soft,
} from '../setup/look/parts';
