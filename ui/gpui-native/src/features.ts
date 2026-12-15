type Dispose = () => void;

type MountScope = {
  generation: number;
  signal: AbortSignal;
  guard<Args extends unknown[]>(callback: (...args: Args) => undefined): (...args: Args) => void;
  // Prepare only reads or computes. Apply effects in the synchronous commit.
  guardAsync<Args extends unknown[], Result>(
    prepare: (...args: Args) => Promise<Result>,
    commit: (result: Result) => undefined,
  ): (...args: Args) => Promise<void>;
};

type Start = (scope: MountScope) => undefined;
type Mount = (id: string, generation: number) => Dispose;

// Create one mount registry per workspace. Equal generations can remount in
// that workspace, so the transport must reject replayed mount requests.
export function createFeatureMount(registrations: ReadonlyMap<string, Start>): Mount {
  const lifetimes = new Map<string, { generation: number; controller?: AbortController }>();

  return (id, generation) => {
    const start = registrations.get(id);
    if (!start) throw new Error(`Cannot mount unregistered feature: ${id}`);
    if (!Number.isSafeInteger(generation) || generation < 0) {
      throw new RangeError(`Cannot mount ${id} with invalid generation: ${generation}`);
    }

    const previous = lifetimes.get(id);
    if (previous && generation < previous.generation) {
      throw new Error(`Cannot mount ${id} with stale generation: ${generation}`);
    }

    const controller = new AbortController();
    const signal = controller.signal;
    const lifetime = { generation, controller };
    // Keep the generation after disposal so late requests cannot remount an older worker.
    const dispose = () => {
      if (lifetimes.get(id) === lifetime) lifetimes.set(id, { generation });
      controller.abort();
    };

    lifetimes.set(id, lifetime);
    previous?.controller?.abort();
    try {
      if (!signal.aborted) {
        start({
          generation,
          signal,
          guard(callback) {
            return (...args) => {
              if (!signal.aborted) callback(...args);
            };
          },
          guardAsync(prepare, commit) {
            return async (...args) => {
              if (signal.aborted) return;
              const result = await prepare(...args);
              if (!signal.aborted) commit(result);
            };
          },
        });
      }
    } catch (error) {
      dispose();
      throw error;
    }
    return dispose;
  };
}

export const mount = createFeatureMount(new Map());
