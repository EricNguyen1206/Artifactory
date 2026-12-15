type Dispose = () => void;

type MountScope = {
  generation: number;
  signal: AbortSignal;
  guard<Args extends unknown[]>(callback: (...args: Args) => void): (...args: Args) => void;
};

type Start = (scope: MountScope) => void;
type Mount = (id: string, generation: number) => Dispose;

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
