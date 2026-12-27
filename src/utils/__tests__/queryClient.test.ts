import { QueryObserver } from '@tanstack/react-query';
import { expect, it } from 'vitest';
import { invalidateResources, queryClient, RESOURCE_KEYS } from '../../queryClient';

it('propagates active refresh failures only when requested by the operation', async () => {
  const observer = new QueryObserver(queryClient, {
    queryKey: RESOURCE_KEYS.instances,
    initialData: [],
    staleTime: Infinity,
    retry: false,
    queryFn: async () => {
      throw new Error('offline');
    },
  });
  const unsubscribe = observer.subscribe(() => {});
  try {
    await expect(invalidateResources([RESOURCE_KEYS.instances], true)).rejects.toThrow('offline');
    await expect(invalidateResources([RESOURCE_KEYS.instances])).resolves.toBeUndefined();
  } finally {
    unsubscribe();
    queryClient.clear();
  }
});
