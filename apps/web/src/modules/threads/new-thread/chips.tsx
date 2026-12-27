/*
 * The new-thread composer's chips and `+` menu (threads-composer TC3, mockup `newPane`): the tool
 * row holds the `+` menu and the model chip; the row under the box holds the project, machine and
 * branch chips, then the permission chip at the end. Each takes the draft (`DraftProps`) and
 * reports its changes through `change`; `error` is the server's message for its field, shown under
 * the chip. One file each, re-exported here.
 */
export { BranchChip } from './BranchChip';
export { MachineChip } from './MachineChip';
export { ModelChip } from './ModelChip';
export { NewPermissionChip } from './NewPermissionChip';
export { NewPlusMenu } from './NewPlusMenu';
export { ProjectPickerChip } from './ProjectPickerChip';
