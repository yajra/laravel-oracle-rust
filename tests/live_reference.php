<?php

// Run only against a disposable test schema. The generated table is dropped on exit.
use Illuminate\Database\UniqueConstraintViolationException;
use Yajra\Oci8\Connectors\OracleConnector;
use Yajra\Oci8\Oci8Connection;

if (PHP_SAPI !== 'cli' || ! isset($_SERVER['argv'][1])) {
    throw new InvalidArgumentException('Pass the path to the Laravel OCI8 checkout.');
}
$root = $_SERVER['argv'][1];
require $root.'/vendor/autoload.php';

$cfg = (require $root.'/src/config/oracle.php')['oracle'];
if (getenv('OCI8_TEST') !== '1' || $cfg['prefix_schema'] !== '' || $cfg['prefix'] !== '') {
    throw new RuntimeException('Use a dedicated schema with OCI8_TEST=1 and no prefix.');
}

$connect = function () use ($cfg) {
    $db = new Oci8Connection((new OracleConnector)->connect($cfg), '', '', $cfg);
    $db->setSessionVars($cfg['sessionVars'] + ['EDITION' => $cfg['edition']]);

    return $db;
};
$db = $connect();
$name = 'jobs_'.bin2hex(random_bytes(4));
$schema = $db->getSchemaBuilder();
$schema->create($name, function ($table) {
    $table->id();
    $table->string('name', 50)->unique();
    $table->integer('budget')->nullable();
    $table->text('notes')->nullable();
    $table->binary('payload')->nullable();
});
try {
    $table = fn () => $db->table($name);
    $caller = new class
    {
        public function insert($table): int
        {
            return $table->insertGetId(['name' => 'Alice', 'budget' => null]);
        }
    };
    $id = $caller->insert($table());
    $table()->insert([['name' => 'Bruno', 'budget' => 15], ['name' => 'Abby', 'budget' => 30]]);
    $read = fn () => $table()->select('id', 'name', 'budget')->orderBy('id')->get()->map(fn ($row) => array_values((array) $row))->all();
    $report = function ($key, $value) {
        echo $key, "\t", json_encode($value, JSON_THROW_ON_ERROR), "\n";
    };
    $report('columns', array_map(fn ($c) => [$c['name'], $c['type_name'], $c['type'], $c['nullable'], $c['auto_increment'], $c['length'], $c['precision']], $schema->getColumns($name)));
    $report('indexes', array_map(fn ($i) => [$i['columns'], $i['type'], $i['unique'], $i['primary']], $schema->getIndexes($name)));
    $report('id', $id);
    $report('inserted', $read());
    $report('page', $table()->whereLike('name', 'a%')->orderBy('id')->offset(1)->limit(1)->pluck('name')->all());
    $report('sensitive', $table()->whereLike('name', 'a%', true)->count());
    $report('split', $table()->whereIn('id', range(1, 1001))->count());
    $report('empty', $table()->whereIn('id', [])->count());
    $report('updated', $table()->where('id', $id)->update(['budget' => 12]));
    $table()->upsert([['name' => 'Bruno', 'budget' => 99], ['name' => 'Dana', 'budget' => 77]], ['name'], ['budget']);
    $report('merged', $read());
    try {
        $db->transaction(function () use ($table) {
            $table()->where('name', 'Bruno')->delete();
            $table()->insert(['name' => 'Alice']);
        });
        throw new RuntimeException('Expected a unique constraint error');
    } catch (UniqueConstraintViolationException) {
        $report('rollback', $connect()->table($name)->orderBy('id')->pluck('name')->all());
    }
    $report('deleted', $table()->where('name', 'Abby')->delete());
    $report('final', $read());
    $notes = str_repeat('abc', 2000);
    $bytes = "\x00\xff\x01".str_repeat('xyz', 2000);
    $lobId = $table()->insertLob(['name' => 'LOB', 'notes' => $notes], ['payload' => $bytes]);
    $record = $table()->where('id', $lobId)->first();
    $report('lobs', [$record->notes === $notes, $record->payload === $bytes]);

    $rates = 'rates_'.bin2hex(random_bytes(4));
    $schema->create($rates, function ($table) {
        $table->integer('job_id');
        $table->integer('amount');
        $table->integer('inactive');
    });
    try {
        $db->table($rates)->insert([
            ['job_id' => 1, 'amount' => 80, 'inactive' => 0],
            ['job_id' => 2, 'amount' => 30, 'inactive' => 0],
            ['job_id' => 5, 'amount' => 25, 'inactive' => 1],
        ]);
        $joined = fn () => $db->table($name.' as j')->join($rates.' as r', 'j.id', '=', 'r.job_id');
        $report('joined', $joined()->where('r.inactive', 0)->updateFrom(['budget' => $db->raw('r.amount')]));
        $report('qualified', $joined()->where('r.inactive', 1)->update(['j.budget' => 40]));
        $report('increment', $table()->where('id', 1)->incrementEach(['budget' => 4], ['name' => 'Alicia']));
        $report('adjusted', $read());
        $report('totals', [$table()->min('budget'), $table()->max('budget'), $table()->sum('budget'), $table()->avg('budget')]);
        $report('distinct', $db->table($rates)->distinct(['inactive', 'amount'])->count());
        $report('grouped', $db->table($rates)->select('inactive')->groupBy('inactive')->getCountForPagination());
        $report('where-between', $db->table($name.' as j')->whereBetween(
            $db->table($rates)->select('amount')->whereColumn('job_id', 'j.id')->where('inactive', 0),
            [20, 50]
        )->pluck('name')->all());
        $report('top', $db->table($rates)->groupLimit(1, 'inactive')->orderByDesc('amount')->pluck('amount')->sort()->values()->all());
        $report('union', $table()->select('name')->where('budget', '<', 40)
            ->unionAll($table()->select('name')->where('budget', '>=', 40))->orderBy('name')->offset(1)->limit(2)->pluck('name')->all());
    } finally {
        $schema->drop($rates);
    }
} finally {
    $schema->drop($name);
}
