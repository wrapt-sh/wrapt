---
title: Loops
description: Work that repeats, done by an agent on a schedule, with a record of every run and your approval where you want it.
---

A loop is work that an agent does again and again: a digest every Monday, a check every night, a first answer to each new request. You write down once what to do. Wrapt starts it, keeps a record and brings you the results.

## Make one

Open **Loops** and choose a template, or **Custom loop** to write your own.

| Field | What to choose |
|---|---|
| **Instructions** | What the agent has to do, in plain words. Say what a good result looks like |
| **Runs** | On a schedule: every hour, every day, on weekdays, on Mondays, at night or your own pattern. Or only when you start it. Some templates also run when something happens in Wrapt |
| **Kind** | **Agent, no machine** reads and writes in Wrapt. **VM** also gets a machine with your repository, for work on code |
| **Results** | **Apply automatically**, **Every result needs approval**, or apply only the results the agent is sure about |
| **It can write** | What the loop may change at all, such as notes or tasks |

What each kind needs:

- **Agent, no machine** uses an Anthropic API key that belongs to the server. Add it to `~/.workplace/server/extra.env` and run `wrapt server up`:

  ```sh
  WRAPT__AI__ANTHROPIC__API_KEY=your-key
  ```

- **VM** needs a [runner and an AI account](./threads.md#give-agents-a-place-to-work), as a thread does.

## Try it, then publish it

A new loop is a draft. It does nothing until you publish it.

1. Choose **Test**. The agent does the work once, but nothing is applied and nothing reaches your Inbox.
2. Read the run: what it looked at, what it wanted to change and why.
3. Change the instructions until the result is right.
4. Choose **Publish**. Wrapt lists what this version may read and change. Check the list and confirm.

If you edit the loop later, the published version keeps running until you publish the new one.

## Look at the results

When a result needs approval, it waits in your Inbox and on the page of the loop. You see what would change and why. Accept it, edit it first, or discard it. You can also accept all changes of the same kind at once.

Every run stays in the loop's history, with its log. So you can answer later why a task exists or who changed a note.

## Start, pause and go back

- **Run now** starts a run without waiting for the schedule.
- **Pause** stops the schedule. **Resume** starts it again.
- **Versions** shows every version you published.

The same from the command line:

```sh
wrapt loop list
wrapt loop run L-3
wrapt loop runs L-3
wrapt loop pause L-3
```

After three failed runs in a row, Wrapt pauses the loop and tells you in the Inbox.

## Write good instructions

- **One job for each loop.** Two small loops are easier to check than a large one.
- **Say where to look,** for example: "Read the notes in the space Support that changed since the last run."
- **Say when to do nothing.** "If there is nothing new, write nothing" saves you a review.
- **Start with approval on.** Let it apply results by itself once you have accepted a few without a change.

A plugin can bring loop templates of its own. See [Write a plugin](./write-a-plugin.md).
