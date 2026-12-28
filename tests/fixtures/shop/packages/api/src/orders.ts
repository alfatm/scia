/** Orders of one customer. */
export class Orders {
  private readonly names: string[] = [];

  /** Adds one, and tells how many there are. */
  place(name: string): number {
    this.names.push(name);
    return this.names.length;
  }

  get last(): string | undefined {
    return this.names.at(-1);
  }
}

export class Places {
  place(row: number): number {
    return row;
  }
}

export interface Named {
  name: string;
}

export function label(named: Named): string {
  return `order of ${named.name}`;
}

export function unused(): number {
  return 1;
}

// `any` hides the type from the server.
export const loose = (orders: any) => orders.place("loose");
