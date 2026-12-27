import type {
  CallInput,
  Choice,
  CollectionMode,
  HxModule,
  JsonObject,
  MessageType,
  ModuleHost,
} from '@wrapt/analytics-core';

export interface InitOptions {
  /** Public write key of the property. */
  key: string;
  /** Base path or URL of the first-party endpoint; default `/_hx`. */
  apiHost?: string;
  /** `web` (marketing site; autocapture on) or `app` (product; autocapture off). */
  mode?: 'web' | 'app';
  autocapture?: boolean;
  forms?: boolean;
  /** Hosts whose links get the `_hxl` linker parameter. */
  crossDomain?: string[];
  policy?: { mode: CollectionMode; version: number };
  release?: string;
  environment?: string;
  namespace?: string;
  hashRouting?: boolean;
  /** Also load the flags module (`{apiHost}/x.js`, DT9); default false. */
  flags?: boolean;
}

export interface ConsentOptions {
  source?: 'api' | 'cmp' | 'gpc' | 'form';
  cmpVersion?: string;
}

/** Input of `WebModuleHost.send`: a call plus the evidence marker (D7a). */
export type SendInput = CallInput & {
  /** Marks a consent-evidence record (`context.harness.evidence: true`). */
  evidence?: true;
};

/** What modules get: the core host plus an ungated sender for consent-evidence style messages. */
export interface WebModuleHost extends ModuleHost {
  /**
   * Builds a message with the tracker's context (library, wrapt, page, screen, locale,
   * campaign) and queues it OUTSIDE the consent gate and without identity stamping: the caller
   * supplies `anonymousId`/`userId`/`consent`. `input.evidence` (or a call context carrying
   * `wrapt.evidence`) marks evidence; the tracker's own `context.harness` is always kept.
   */
  send(type: MessageType, input: SendInput): void;
  /**
   * An `identify` message through the normal gate and identity snapshot, without changing the
   * tracker's `userId` (the forms module: traits of an anonymous visitor, WEB-FR-44).
   */
  identify(traits: JsonObject): void;
  /** The policy version in force (for consent-evidence records, D7a). */
  policyVersion(): number;
  /**
   * Whether `init` has run. `onChange` fires once when it completes, so a module set up in the
   * combined build (before `init`) can tell "consent not decided yet" from "no device use".
   */
  inited(): boolean;
}

export interface WebModule extends HxModule {
  setup(host: WebModuleHost): void;
  /** Exposed by `hx.use` as `hx[module.name]`; a name that is an `Hx` method is refused. */
  api?: object;
}

export interface Hx {
  init(options: InitOptions): void;
  track(event: string, props?: JsonObject): void;
  page(props?: JsonObject): void;
  identify(userId: string, traits?: JsonObject): void;
  group(type: string, key: string, traits?: JsonObject): void;
  consent(choice: Choice, options?: ConsentOptions): void;
  reset(): void;
  debug(on?: boolean): void;
  use(module: WebModule): void;
  flush(): Promise<void>;
  /** Removes listeners and timers (tests, SPA teardown). */
  destroy(): void;
}
