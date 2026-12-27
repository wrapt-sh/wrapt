/**
 * Typed facade over the vendored GrowthBook core (`vendor/growthbook`, plan D1).
 * This is the only module that imports the vendored files.
 */

import * as core from '../vendor/growthbook/core.mjs';
import * as mongrule from '../vendor/growthbook/mongrule.mjs';
import * as util from '../vendor/growthbook/util.mjs';
import type {
  Attributes,
  EvalContext,
  Experiment,
  FeatureDefinition,
  FeatureResult,
  Result,
  StickyAssignmentsDocument,
  UserContext,
} from '../vendor/growthbook/types/growthbook';

export type {
  Attributes,
  EvalContext,
  Experiment,
  FeatureDefinition,
  FeatureResult,
  Result,
  StickyAssignmentsDocument,
  UserContext,
};

export const evalFeature = core.evalFeature;
export const runExperiment = core.runExperiment;
export const getStickyBucketAttributes = core.getStickyBucketAttributes;
export const getStickyBucketAttributeKey = core.getStickyBucketAttributeKey;
export const evalCondition = mongrule.evalCondition;
export const hash = util.hash;
export const getBucketRanges = util.getBucketRanges;
export const chooseVariation = util.chooseVariation;
export const inNamespace = util.inNamespace;
export const getEqualWeights = util.getEqualWeights;

export interface ContextInput {
  features?: Record<string, FeatureDefinition>;
  savedGroups?: Record<string, unknown>;
  attributes?: Attributes;
  forcedVariations?: Record<string, number>;
  qaMode?: boolean;
  enabled?: boolean;
  url?: string;
  trackingCallback?: (experiment: Experiment<unknown>, result: Result<unknown>) => void;
  stickyBucketAssignmentDocs?: UserContext['stickyBucketAssignmentDocs'];
  saveStickyBucketAssignmentDoc?: UserContext['saveStickyBucketAssignmentDoc'];
}

/** Builds an evaluation context the way GrowthBook's own client does (`GrowthBookClient._getEvalContext`). */
export function makeContext(input: ContextInput): EvalContext {
  const user: UserContext = {
    attributes: input.attributes ?? {},
    ...(input.forcedVariations ? { forcedVariations: input.forcedVariations } : {}),
    ...(input.qaMode !== undefined ? { qaMode: input.qaMode } : {}),
    ...(input.enabled !== undefined ? { enabled: input.enabled } : {}),
    ...(input.url !== undefined ? { url: input.url } : {}),
    ...(input.trackingCallback ? { trackingCallback: input.trackingCallback } : {}),
    ...(input.stickyBucketAssignmentDocs
      ? { stickyBucketAssignmentDocs: input.stickyBucketAssignmentDocs }
      : {}),
    ...(input.saveStickyBucketAssignmentDoc
      ? { saveStickyBucketAssignmentDoc: input.saveStickyBucketAssignmentDoc }
      : {}),
  };
  return {
    user,
    global: {
      features: input.features ?? {},
      savedGroups: input.savedGroups as never,
      log: () => undefined,
    },
    stack: { evaluatedFeatures: new Set() },
  };
}
