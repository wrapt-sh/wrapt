import { useState } from 'react';

export function Counter({ on }: { on: boolean }) {
  if (on) {
    useState(0);
  }
  return null;
}
