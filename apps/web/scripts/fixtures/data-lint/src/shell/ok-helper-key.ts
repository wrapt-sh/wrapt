const entityKey = (scope: string, ref: string) => [scope, 'entity', ref] as const;
export const options = { queryKey: entityKey('shell', 'PC-1') };
export const unrelated = { items: ['a', 'b'] };
