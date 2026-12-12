<?php

// Run with the path to a Laravel OCI8 13.14.1 checkout with its Composer dependencies.
use Yajra\Oci8\Connectors\OracleConnector;
use Yajra\Oci8\Oci8Connection;
use Yajra\Oci8\Schema\OracleBlueprint;

if (PHP_SAPI !== 'cli' || ! isset($_SERVER['argv'][1])) {
    throw new InvalidArgumentException('Pass the path to the Laravel OCI8 checkout.');
}
$root = $_SERVER['argv'][1];
require $root.'/vendor/autoload.php';

function emit(string $name, string $sql, array $bindings = []): void
{
    $n = 0;
    $sql = preg_replace_callback('/\?/', function () use (&$n) {
        return ':'.++$n;
    }, $sql);
    echo $name, "\t", $sql, "\t", json_encode($bindings, JSON_UNESCAPED_SLASHES | JSON_UNESCAPED_UNICODE | JSON_THROW_ON_ERROR), "\n";
}

$connector = new class extends OracleConnector
{
    public function descriptor(array $config): string
    {
        return $this->getDsn($config);
    }
};
$base = ['host' => 'db', 'database' => 'xe', 'port' => '1521', 'connect_timeout' => '8',
    'retry_count' => '3', 'retry_delay' => '1', 'transport_connect_timeout' => '60', 'expire_time' => '5'];
foreach (['11g', '12c', '12cR2', '19c', '21c', '23ai'] as $version) {
    $settings = ['server_version' => $version] + $base;
    emit("$version/sid", $connector->descriptor($settings));
    emit("$version/cluster", $connector->descriptor(['host' => 'db, db2', 'service_name' => 'service', 'load_balance' => 'no'] + $settings));
    $db = new Oci8Connection(fn () => null, '', '', $settings);
    $users = fn () => $db->table('users');
    $queries = [
        'page' => $users()->select('id', 'email')->whereLike('name', 'A%')->orderBy('id')->limit(2)->offset(1),
        'single' => $users()->where('id', 7)->limit(1),
        'offset' => $users()->orderByDesc('id')->offset(4),
        'null' => $users()->whereNull('deleted_at')->whereNotIn('id', []),
        'alias' => $db->table('sales.users as u')->select('u.id as user_id', 'u.name')->whereIn('u.id', [2, 8])->limit(2),
        'date' => $users()->whereDate('created_at', '2024-01-10')->whereTime('created_at', '>=', '18:20')->whereYear('updated_at', 2025),
        'regex' => $users()->where('name', '~*', 'a.*')->where('name', 'not regexp', 'b'),
        'group' => $users()->select('org_id')->groupBy('org_id')->having('org_id', '>', 1)->orderBy('org_id'),
        'join' => $db->table('users as u')->leftJoin('orders as o', 'u.id', '=', 'o.user_id')->select('u.id', 'o.total'),
        'or' => $users()->where('active', 1)->where(fn ($q) => $q->where('id', '<', 5)->orWhere('id', '>', 10)),
        'lock' => $users()->where('id', 1)->lockForUpdate()->limit(1),
    ];
    if ($version !== '11g') {
        $queries['json'] = $users()->select('data->name as name')->whereJsonContainsKey('data->nested->key')->whereJsonLength('data->items', '>', 1);
    }
    foreach ($queries as $name => $query) {
        emit("$version/$name", $query->toSql(), $query->getBindings());
    }

    $db->useDefaultSchemaGrammar();
    $table = new OracleBlueprint($db, 'jobs');
    $table->create();
    $table->id();
    $table->string('name', 50);
    $table->json('settings')->nullable();
    $table->binary('payload')->nullable();
    emit("$version/ddl", $table->toSql()[0]);
}
$db = new Oci8Connection(fn () => null, '', 'app_', ['prefix_schema' => 'hr']);
emit('prefix', $db->table('users as u')->select('u.id')->toSql());
emit('proc', $db->createSqlFromProcedure('billing.sync', ['account' => 3, 'mode' => 'all'], ':cursor'));
