export const options = (ref: string) => ({
  queryKey: ['demo', 'entity', ref] as const,
  queryFn: () => ref,
});
