type Picks = Record<string, string>;

// Pending includes the in-flight values so refreshes cannot replace unsaved edits.
export function persistence(pending: Picks, save: (batch: Picks) => Promise<void>) {
  let writing: Promise<void> | undefined;
  async function drain() {
    try {
      while (Object.keys(pending).length) {
        const batch = { ...pending };
        await save(batch);
        for (const [key, value] of Object.entries(batch)) {
          if (pending[key] === value) delete pending[key];
        }
      }
    } finally {
      writing = undefined;
    }
  }
  return () => writing ??= Promise.resolve().then(drain);
}
