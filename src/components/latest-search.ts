type SearchHandlers<T> = {
  success: (value: T) => void;
  error: (reason: unknown) => void;
  settled: () => void;
};

export class LatestSearch {
  private generation = 0;

  invalidate() { this.generation += 1; }

  async run<T>(operation: () => Promise<T>, handlers: SearchHandlers<T>) {
    const generation = ++this.generation;
    try {
      const result = await operation();
      if (generation === this.generation) handlers.success(result);
    } catch (error) {
      if (generation === this.generation) handlers.error(error);
    } finally {
      if (generation === this.generation) handlers.settled();
    }
  }
}
