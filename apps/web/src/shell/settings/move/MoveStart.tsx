import { useQuery } from '@tanstack/react-query';
import { useEffect, useState, type ReactNode } from 'react';
import { appLocation } from '@/boot/location';
import { useShellServices } from '@/shell/services';
import { LoadingState } from '@/shell/states/States';
import { invalidateQueries } from '@/data/bound-queries';
import type { MoveAwaiting, MoveChoiceKind, MoveServer } from './api';
import { Arrived } from './Arrived';
import { DigitalOceanForm } from './DoServer';
import {
  clearReturnParams,
  peekPairedDraft,
  readDigitalOceanReturn,
  rememberedServer,
  rememberServer,
  type FlowContext,
  type FlowStep,
} from './flow';
import { AwsForm, KubernetesForm, OwnServerForm, PasteStep } from './OtherServers';
import { PairedFlow } from './PairedForm';
import { invalidateMove, moveReconnectQuery, moveServerQuery, moveTargetsQuery } from './queries';
import { ServerProgress } from './ServerProgress';
import { ToComputerEnded, ToComputerForm, ToComputerWait } from './ToComputer';
import { WhereStep } from './Where';

const WAITING: readonly MoveAwaiting['state'][] = ['waiting', 'connecting', 'connected'];
const ENDED: readonly MoveAwaiting['state'][] = ['expired', 'failed'];

/** A server the person left while it was being set up: its progress comes back. */
function Resumed({
  id,
  ctx,
  onBack,
  onForget,
  onReview,
  onStartOver,
  onCreated,
  onCheck,
}: {
  id: string;
  ctx: FlowContext;
  onBack: () => void;
  onForget: () => void;
  onReview: () => void;
  onStartOver: () => void;
  onCreated: (server: MoveServer) => void;
  /** A paired machine's install: back to Check it. */
  onCheck: () => void;
}) {
  const { api } = useShellServices();
  const server = useQuery(moveServerQuery(api, id));
  const gone =
    server.isError ||
    (server.data !== undefined && ['destroyed', 'released'].includes(server.data.state));
  useEffect(() => {
    if (gone) {
      onForget();
      onBack();
    }
  }, [gone, onForget, onBack]);
  if (server.data === undefined) return gone ? null : <LoadingState label="Loading the server" />;
  if (server.data.provider === 'paired') {
    return (
      <PairedFlow
        ctx={ctx}
        resumed={server.data}
        onBack={onBack}
        onReview={onReview}
        onForget={onForget}
        onCreated={onCreated}
        onCheck={onCheck}
      />
    );
  }
  return (
    <ServerProgress
      initial={server.data}
      ctx={ctx}
      onBack={onBack}
      onForget={onForget}
      onReview={onReview}
      onStartOver={onStartOver}
    />
  );
}

/**
 * The first state of Settings > Move Wrapt, when no move is under way: after a move, where
 * Wrapt came from; then "Where should Wrapt go?", and the form of the choice, the progress of a
 * server being set up, or the wait for a computer (OV4g).
 */
export function MoveStart({
  ctx,
  awaiting,
  onConnect,
}: {
  ctx: FlowContext;
  awaiting: MoveAwaiting | null | undefined;
  onConnect: (link: string, homeNetwork: boolean) => void;
}) {
  const { api } = useShellServices();
  const [returned] = useState(() => readDigitalOceanReturn(appLocation().search));
  useEffect(() => {
    if (returned !== null) clearReturnParams();
  }, [returned]);
  const [step, setStep] = useState<FlowStep>(
    returned !== null
      ? { kind: 'form', choice: 'digitalocean' }
      : // The person signed in again in the middle of a paired machine's Check it.
        peekPairedDraft() !== null
        ? { kind: 'form', choice: 'paired_machine' }
        : { kind: 'where' },
  );
  const [pairedKey, setPairedKey] = useState(0);
  const [pick, setPick] = useState<MoveChoiceKind | null>(null);
  const [resume, setResume] = useState<string | null>(() =>
    returned === null ? rememberedServer() : null,
  );
  const [created, setCreated] = useState<{ server: MoveServer; account: string } | null>(null);
  const [dismissed, setDismissed] = useState(false);
  const reconnect = useQuery(moveReconnectQuery(api));

  const where = () => {
    ctx.ok();
    setPick(null);
    setStep({ kind: 'where' });
  };
  const forget = () => {
    rememberServer(null);
  };
  const review = () => {
    setCreated(null);
    setResume(null);
    setStep({ kind: 'where' });
    void invalidateMove(api);
    void invalidateQueries({ queryKey: moveTargetsQuery(api).queryKey });
  };
  const remember = (server: MoveServer) => {
    rememberServer(server.id);
  };
  const startOver = () => {
    setCreated(null);
    setResume(null);
    where();
  };
  /** A paired machine's Check it again, from the draft it saved (Back, Start over, a stale sign-in). */
  const checkPaired = () => {
    setCreated(null);
    setResume(null);
    setStep({ kind: 'form', choice: 'paired_machine' });
    setPairedKey((key) => key + 1);
  };
  const common = {
    ctx,
    onBack: where,
    onReview: review,
    onForget: forget,
    onCreated: remember,
    onStartOver: startOver,
  };

  let body: ReactNode;
  if (awaiting != null && WAITING.includes(awaiting.state)) {
    body = <ToComputerWait />;
  } else if (awaiting != null && ENDED.includes(awaiting.state) && !dismissed) {
    body = (
      <ToComputerEnded
        awaiting={awaiting}
        onRetry={() => {
          setDismissed(true);
          setStep({ kind: 'form', choice: 'computer' });
        }}
      />
    );
  } else if (resume !== null) {
    body = (
      <Resumed
        id={resume}
        ctx={ctx}
        onBack={() => {
          setResume(null);
        }}
        onForget={forget}
        onReview={review}
        onStartOver={startOver}
        onCreated={remember}
        onCheck={checkPaired}
      />
    );
  } else if (created !== null) {
    body = (
      <ServerProgress
        initial={created.server}
        account={created.account}
        ctx={ctx}
        onBack={() => {
          setCreated(null);
        }}
        onForget={forget}
        onReview={review}
      />
    );
  } else if (step.kind === 'where') {
    body = (
      <WhereStep
        pick={pick}
        onPick={setPick}
        onContinue={() => {
          if (pick === null) return;
          ctx.ok();
          setStep(pick === 'existing' ? { kind: 'paste' } : { kind: 'form', choice: pick });
        }}
      />
    );
  } else if (step.kind === 'paste') {
    body = <PasteStep busy={ctx.busy} onBack={where} onConnect={onConnect} />;
  } else {
    switch (step.choice) {
      case 'digitalocean':
        body = (
          <DigitalOceanForm
            returned={returned}
            ctx={ctx}
            onBack={where}
            onCreated={(server, account) => {
              remember(server);
              setCreated({ server, account });
            }}
          />
        );
        break;
      case 'aws':
        body = <AwsForm {...common} />;
        break;
      case 'kubernetes':
        body = <KubernetesForm {...common} />;
        break;
      case 'own_server':
        body = <OwnServerForm {...common} />;
        break;
      case 'paired_machine':
        body = (
          <PairedFlow
            key={pairedKey}
            ctx={ctx}
            onBack={where}
            onReview={review}
            onForget={forget}
            onCreated={remember}
            onCheck={checkPaired}
          />
        );
        break;
      case 'computer':
        body = <ToComputerForm ctx={ctx} onBack={where} />;
        break;
      default:
        body = null;
    }
  }

  return (
    <>
      {reconnect.data?.moved_from == null ? null : <Arrived reconnect={reconnect.data} ctx={ctx} />}
      {body}
    </>
  );
}
