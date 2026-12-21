/** Resolve/reject with a timeout so a stuck IPC or network call cannot leave a
 * button in a permanent loading state. */
export function withTimeout<T>(
  promise: Promise<T>,
  ms: number,
  text: string,
): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const timer = window.setTimeout(() => reject(new Error(text)), ms);
    promise.then(
      (value) => {
        window.clearTimeout(timer);
        resolve(value);
      },
      (err) => {
        window.clearTimeout(timer);
        reject(err);
      },
    );
  });
}
