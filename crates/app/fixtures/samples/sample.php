<?php

declare(strict_types=1);

namespace App\Services;

use App\Models\Ticket;
use Illuminate\Support\Collection;

/**
 * Finds tickets for a workspace.
 */
final class TicketFinder
{
    public const DEFAULT_LIMIT = 25;

    public function __construct(private readonly string $workspace)
    {
    }

    /** @return Collection<int, Ticket> */
    public function open(?int $limit = null): Collection
    {
        $limit ??= self::DEFAULT_LIMIT;

        return Ticket::query()
            ->where('workspace', $this->workspace)
            ->whereNull('finished_at')
            ->orderByDesc('created_at')
            ->limit($limit)
            ->get()
            ->map(fn (Ticket $t) => $t->setAttribute('label', "{$t->key}: {$t->title}"));
    }
}
