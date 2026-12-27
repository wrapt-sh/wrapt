/*
 * The modals of the A/B screens. B1-B3 mount them through these names and props (`onClose` ends a
 * dialog, and each one is told what it acts on); B4 (DT10b group 9) builds them in their own
 * files, and this file keeps the one import path.
 */
export { NewTestDialog, type NewTestDialogProps } from './NewTestDialog';
export {
  DecideDialog,
  ExtendDialog,
  RejectDialog,
  StopDialog,
  type DecideDialogProps,
  type ExtendDialogProps,
} from './DecisionDialogs';
export { ManualResultsDialog } from './ManualResultsDialog';
