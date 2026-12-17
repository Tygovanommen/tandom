interface Ticket {
  key: string;
  title: string;
  finishedAt?: Date;
}

export async function openTickets(workspace: string, limit = 25): Promise<Ticket[]> {
  const res = await fetch(`/api/workspaces/${workspace}/tickets?limit=${limit}`);
  if (!res.ok) {
    throw new Error(`Request failed: ${res.status}`);
  }
  const tickets: Ticket[] = await res.json();
  return tickets.filter((t) => t.finishedAt === undefined);
}
