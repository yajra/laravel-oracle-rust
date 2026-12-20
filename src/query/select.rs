use super::{
    Compiler, Error, OracleConfig, Order, Predicate, Query, Result, Statement, expression::alias,
    ident,
};
use crate::{Version, col};
use std::collections::{BTreeSet, HashMap};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Aggregate {
    Min,
    Max,
    Sum,
    Avg,
    Count,
}

impl Aggregate {
    fn sql(self) -> &'static str {
        match self {
            Self::Min => "min",
            Self::Max => "max",
            Self::Sum => "sum",
            Self::Avg => "avg",
            Self::Count => "count",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Join {
    Inner,
    Left,
    Right,
    Cross,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lock {
    Update,
    NoWait,
    SkipLocked,
    Wait(u32),
}

#[derive(Clone, Debug)]
struct Joining {
    kind: Join,
    table: String,
    subquery: Option<Box<Select>>,
    on: Option<Predicate>,
    lateral: bool,
}

impl Joining {
    fn visit_columns(&self, visit: &mut dyn FnMut(&str)) {
        if let Some(on) = &self.on {
            on.visit_columns(visit);
        }
        if self.lateral
            && let Some(sub) = &self.subquery
        {
            sub.visit_outer_columns(visit);
        }
    }
}

fn table_reference(table: &str) -> &str {
    let (name, alias) = super::expression::table_alias(table);
    alias.unwrap_or_else(|| name.rsplit('.').next().unwrap_or_default())
}

fn column_table(column: &str) -> Option<&str> {
    let (table, _) = column.split("->").next()?.rsplit_once('.')?;
    table.rsplit('.').next()
}

#[derive(Clone, Copy, Debug)]
pub(super) enum NativeType {
    Json,
    Vector,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Select {
    pub table: String,
    pub columns: Vec<String>,
    pub(super) distances: Vec<(String, Vec<f64>, String)>,
    pub(super) serialize: HashMap<String, NativeType>,
    pub filters: Vec<Predicate>,
    pub distinct: bool,
    joins: Vec<Joining>,
    from: Option<Box<Select>>,
    groups: Vec<String>,
    havings: Vec<Predicate>,
    orders: Vec<Order>,
    unions: Vec<(bool, Select)>,
    limit: Option<u64>,
    offset: Option<u64>,
    group_limit: Option<(u64, String)>,
    lock: Option<Lock>,
}
impl Select {
    pub(super) fn new(table: &str) -> Self {
        Self {
            table: table.to_owned(),
            ..Self::default()
        }
    }
    pub(super) fn target_reference(&self) -> &str {
        table_reference(&self.table)
    }

    /// A correlated subquery can refer to outer joins. Its own names shadow outer aliases.
    pub(super) fn visit_outer_columns(&self, visit: &mut dyn FnMut(&str)) {
        let mut outer = |column: &str| {
            if let Some(table) = column_table(column)
                && !self.target_reference().eq_ignore_ascii_case(table)
                && !self
                    .joins
                    .iter()
                    .any(|j| table_reference(&j.table).eq_ignore_ascii_case(table))
            {
                visit(column);
            }
        };
        for column in self.columns.iter().chain(&self.groups) {
            outer(alias(column).0);
        }
        for (column, _, _) in &self.distances {
            outer(column);
        }
        for predicate in self.filters.iter().chain(&self.havings) {
            predicate.visit_columns(&mut outer);
        }
        for join in &self.joins {
            join.visit_columns(&mut outer);
        }
        for order in &self.orders {
            if let Order::By(column, _) | Order::VectorDistance(column, _) = order {
                outer(&column.0);
            }
        }
        if let Some((_, column)) = &self.group_limit {
            outer(column);
        }
        for (_, union) in &self.unions {
            union.visit_outer_columns(visit);
        }
    }

    // Oracle requires every alias in an ON clause to be in scope. Order the joins
    // before compiling any of their SQL so positional binds follow the same order.
    fn ordered_joins(&self) -> Vec<&Joining> {
        let joins = &self.joins;
        if joins.len() < 2 {
            return joins.iter().collect();
        }
        let mut aliases = HashMap::new();
        for (i, join) in joins.iter().enumerate() {
            aliases
                .entry(table_reference(&join.table).to_uppercase())
                .or_insert(i);
        }
        let mut dependents = vec![Vec::new(); joins.len()];
        let mut pending = vec![0; joins.len()];
        for (i, join) in joins.iter().enumerate() {
            join.visit_columns(&mut |column| {
                if let Some(table) = column_table(column)
                    && let Some(&source) = aliases.get(&table.to_uppercase())
                    && source != i
                    && dependents[source].last() != Some(&i)
                {
                    dependents[source].push(i);
                    pending[i] += 1;
                }
            });
        }
        if dependents
            .iter()
            .enumerate()
            .all(|(source, users)| users.first().is_none_or(|&i| i > source))
        {
            return joins.iter().collect();
        }
        // Always take the earliest available join, including newly unblocked ones.
        let mut ready = (0..joins.len())
            .filter(|&i| pending[i] == 0)
            .collect::<BTreeSet<_>>();
        let mut sorted = Vec::with_capacity(joins.len());
        while let Some(i) = ready.pop_first() {
            sorted.push(&joins[i]);
            for &next in &dependents[i] {
                pending[next] -= 1;
                if pending[next] == 0 {
                    ready.insert(next);
                }
            }
        }
        if sorted.len() != joins.len() {
            // A cycle has no valid ordering. Preserve the original SQL for diagnosis.
            return joins.iter().collect();
        }
        sorted
    }
    #[cfg(feature = "oci")]
    pub(super) fn simple_table(&self) -> bool {
        self.from.is_none() && self.unions.is_empty() && !self.joined()
    }
    pub(super) fn limited(&self) -> bool {
        self.limit.is_some() || self.offset.is_some()
    }
    pub(super) fn joined(&self) -> bool {
        !self.joins.is_empty()
    }
    pub(super) fn ensure_writable(&self) -> Result<()> {
        if self.from.is_some()
            || self.lock.is_some()
            || self.distinct
            || !self.unions.is_empty()
            || !self.groups.is_empty()
            || !self.havings.is_empty()
            || self.group_limit.is_some()
        {
            return Err(Error::Invalid(
                "cannot write to a locked, distinct, derived, grouped or union query".into(),
            ));
        }
        Ok(())
    }
}

impl<D: AsRef<OracleConfig>> Query<'_, D> {
    pub fn select(mut self, columns: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.plan.serialize.clear();
        self.plan.distances.clear();
        self.plan.columns = columns.into_iter().map(Into::into).collect();
        self
    }
    /// Append a JSON column as text, useful for joined and derived tables.
    pub fn add_json(mut self, column: &str) -> Self {
        self.plan.columns.push(column.to_owned());
        self.plan
            .serialize
            .insert(alias(column).0.to_owned(), NativeType::Json);
        self
    }
    /// Append a VECTOR as text, useful for joined and derived tables.
    pub fn add_vector(mut self, column: &str) -> Self {
        self.plan.columns.push(column.to_owned());
        self.plan
            .serialize
            .insert(alias(column).0.to_owned(), NativeType::Vector);
        self
    }
    /// Append an aliased cosine distance to the select list.
    pub fn select_vector_distance(mut self, column: &str, vector: &[f64], alias: &str) -> Self {
        self.plan
            .distances
            .push((column.into(), vector.into(), alias.into()));
        self
    }
    pub fn order_by_vector_distance(self, column: &str, vector: &[f64]) -> Self {
        self.order_by(Order::VectorDistance(col(column), vector.into()))
    }
    pub fn where_vector_distance_less_than(
        self,
        column: &str,
        vector: &[f64],
        distance: f64,
    ) -> Self {
        self.filter(col(column).vector_distance_less_than(vector, distance))
    }
    /// Filter by minimum cosine similarity, nearest matches first.
    pub fn where_vector_similar_to(self, column: &str, vector: &[f64], similarity: f64) -> Self {
        self.where_vector_distance_less_than(column, vector, 1.0 - similarity)
            .order_by_vector_distance(column, vector)
    }
    pub fn distinct(mut self) -> Self {
        self.plan.distinct = true;
        self
    }
    pub fn filter(mut self, condition: Predicate) -> Self {
        self.plan.filters.push(condition);
        self
    }
    pub fn group_by(mut self, column: &str) -> Self {
        self.plan.groups.push(column.into());
        self
    }
    pub fn having(mut self, condition: Predicate) -> Self {
        self.plan.havings.push(condition);
        self
    }
    pub fn order_by(mut self, order: impl Into<Order>) -> Self {
        self.plan.orders.push(order.into());
        self
    }
    pub fn limit(mut self, n: u64) -> Self {
        self.plan.limit = Some(n);
        self
    }
    pub fn offset(mut self, n: u64) -> Self {
        self.plan.offset = Some(n);
        self
    }
    pub fn group_limit(mut self, n: u64, column: &str) -> Self {
        self.plan.group_limit = Some((n, column.into()));
        self
    }
    pub fn lock(mut self, mode: Lock) -> Self {
        self.plan.lock = Some(mode);
        self
    }
    pub fn lock_for_update(self) -> Self {
        self.lock(Lock::Update)
    }
    pub fn shared_lock(self) -> Self {
        self.lock_for_update()
    }
    pub fn join(mut self, kind: Join, table: &str, on: Predicate) -> Self {
        self.plan.joins.push(Joining {
            kind,
            table: table.into(),
            subquery: None,
            on: Some(on),
            lateral: false,
        });
        self
    }
    pub fn cross_join(mut self, table: &str) -> Self {
        self.plan.joins.push(Joining {
            kind: Join::Cross,
            table: table.into(),
            subquery: None,
            on: None,
            lateral: false,
        });
        self
    }
    pub fn from_sub(mut self, sub: Self, alias: &str) -> Self {
        self.plan.table = alias.into();
        self.plan.from = Some(Box::new(sub.plan));
        self
    }
    pub fn join_sub(mut self, kind: Join, sub: Self, alias: &str, on: Predicate) -> Self {
        self.plan.joins.push(Joining {
            kind,
            table: alias.into(),
            subquery: Some(Box::new(sub.plan)),
            on: Some(on),
            lateral: false,
        });
        self
    }
    pub fn cross_join_sub(mut self, sub: Self, alias: &str) -> Self {
        self.plan.joins.push(Joining {
            kind: Join::Cross,
            table: alias.into(),
            subquery: Some(Box::new(sub.plan)),
            on: None,
            lateral: false,
        });
        self
    }
    pub fn join_lateral(mut self, kind: Join, sub: Self, alias: &str) -> Self {
        self.plan.joins.push(Joining {
            kind,
            table: alias.into(),
            subquery: Some(Box::new(sub.plan)),
            on: None,
            lateral: true,
        });
        self
    }
    pub fn union(mut self, other: Self) -> Self {
        self.plan.unions.push((false, other.plan));
        self
    }
    pub fn union_all(mut self, other: Self) -> Self {
        self.plan.unions.push((true, other.plan));
        self
    }

    /// Page numbers start at one. Take a copy of a query to reuse its filters for another page.
    pub fn for_page(self, page: u64, per_page: u64) -> Result<Self> {
        if page == 0 || per_page == 0 {
            return Err(Error::Invalid("page and per_page must be positive".into()));
        }
        let offset = (page - 1)
            .checked_mul(per_page)
            .ok_or_else(|| Error::Invalid("pagination overflow".into()))?;
        checked_end(offset, per_page)?;
        Ok(self.offset(offset).limit(per_page))
    }

    fn unpaged(&self) -> Select {
        let mut plan = self.plan.clone();
        if plan.group_limit.is_none() {
            plan.orders.clear();
        }
        plan.limit = None;
        plan.offset = None;
        plan.lock = None;
        plan
    }

    /// Count the result before pagination. Preserve groupings, multi-column DISTINCT and unions.
    pub fn count_sql(&self) -> Result<Statement> {
        let plan = self.unpaged();
        let mut c = Compiler::new(self.db.as_ref());
        if !plan.distinct
            && plan.unions.is_empty()
            && plan.group_limit.is_none()
            && plan.groups.is_empty()
            && plan.havings.is_empty()
        {
            let sql = c.select_projected(&plan, Some("count(*) as \"AGGREGATE\""))?;
            return Ok(c.finish(sql));
        }
        let sql = if !plan.distinct && plan.unions.is_empty() && plan.group_limit.is_none() {
            c.select_projected(&plan, Some("1"))?
        } else {
            c.select(&plan)?
        };
        Ok(c.finish(format!(
            "select count(*) as \"AGGREGATE\" from ({sql}) \"LARAVEL_COUNT\""
        )))
    }

    pub fn aggregate_sql(&self, aggregate: Aggregate, column: &str) -> Result<Statement> {
        if aggregate == Aggregate::Count && column == "*" {
            return self.count_sql();
        }
        let mut plan = self.unpaged();
        let mut c = Compiler::new(self.db.as_ref());
        let func = aggregate.sql();
        let field = c.column(column)?;
        let sql = if !plan.unions.is_empty()
            || plan.group_limit.is_some()
            || !plan.groups.is_empty()
            || !plan.havings.is_empty()
        {
            let sub = c.select(&plan)?;
            format!("{func}({field}) as \"AGGREGATE\" from ({sub}) \"LARAVEL_AGGREGATE\"")
        } else {
            let modifier = if plan.distinct { "distinct " } else { "" };
            plan.distinct = false;
            let expr = format!("{func}({modifier}{field}) as \"AGGREGATE\"");
            let sql = c.select_projected(&plan, Some(&expr))?;
            return Ok(c.finish(sql));
        };
        Ok(c.finish(format!("select {sql}")))
    }

    pub fn exists_sql(&self) -> Result<Statement> {
        let mut plan = self.plan.clone();
        plan.lock = None;
        let mut c = Compiler::new(self.db.as_ref());
        let sub = c.select(&plan)?;
        Ok(c.finish(format!(
            "select case when exists ({sub}) then 1 else 0 end from dual"
        )))
    }

    #[cfg(feature = "oci")]
    pub(crate) fn take_first(&self) -> Self {
        let mut q = self.clone();
        if q.plan.group_limit.is_none() {
            q.plan.limit = Some(q.plan.limit.unwrap_or(1).min(1));
        }
        q
    }

    #[cfg(feature = "oci")]
    pub(crate) fn pagination_field(&self) -> Option<&'static str> {
        if self.plan.group_limit.is_some() {
            Some("laravel_row")
        } else if (self.db.as_ref().server_version < Version::V12c || self.plan.lock.is_some())
            && (self.plan.limit.is_some() || self.plan.offset.is_some())
            && !(self.plan.limit == Some(1) && self.plan.offset.is_none())
            && legacy_columns(&self.plan) == "t2.*"
        {
            Some("rn")
        } else {
            None
        }
    }
}

impl Compiler<'_> {
    fn source(&mut self, q: &Select) -> Result<String> {
        if let Some(sub) = &q.from {
            Ok(format!(
                "({}) {}",
                self.select(sub)?,
                ident(&format!("{}{}", self.config.prefix, q.table))
            ))
        } else {
            self.config.aliased_table(&q.table)
        }
    }

    pub(super) fn joins(&mut self, q: &Select) -> Result<String> {
        let mut sql = String::new();
        for join in q.ordered_joins() {
            let kind = match join.kind {
                Join::Left => "left",
                Join::Right => "right",
                Join::Cross => "cross",
                Join::Inner => "inner",
            };
            if join.lateral && self.config.server_version < Version::V12c {
                return Err(Error::Unsupported(
                    "Lateral joins are only supported by Oracle 12c and newer.",
                ));
            }
            if (join.kind == Join::Cross && join.on.is_some())
                || (join.lateral && !matches!(join.kind, Join::Inner | Join::Left))
            {
                return Err(Error::Invalid("invalid join kind".into()));
            }
            sql.push_str(&format!(" {kind} join "));
            if join.lateral {
                sql.push_str("lateral ");
            }
            if let Some(sub) = &join.subquery {
                sql.push_str(&format!(
                    "({}) {}",
                    self.select(sub)?,
                    ident(&format!("{}{}", self.config.prefix, join.table))
                ));
            } else {
                sql.push_str(&self.config.aliased_table(&join.table)?);
            }
            if join.lateral {
                sql.push_str(" on 1 = 1");
            }
            if let Some(on) = &join.on {
                sql.push_str(&format!(" on {}", self.predicate(on)?));
            }
        }
        Ok(sql)
    }

    fn order(&mut self, q: &Select) -> Result<String> {
        if q.orders.is_empty() {
            return Ok(String::new());
        }
        let orders = q
            .orders
            .iter()
            .map(|order| match order {
                Order::By(col, desc) => Ok(format!(
                    "{} {}",
                    self.column(&col.0)?,
                    if *desc { "desc" } else { "asc" }
                )),
                Order::VectorDistance(column, vector) => {
                    let field = self.column(&column.0)?;
                    Ok(format!("{} asc", self.vector_distance(&field, vector)?))
                }
                Order::Random => Ok("DBMS_RANDOM.RANDOM".to_owned()),
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(format!(" order by {}", orders.join(", ")))
    }

    fn projection(&mut self, q: &Select) -> Result<String> {
        if q.columns.is_empty() && q.distances.is_empty() {
            return Ok("*".to_owned());
        }
        let mut fields = q
            .columns
            .iter()
            .map(|name| {
                let (name, alias) = alias(name);
                let mut field = self.column(name)?;
                if let Some(kind) = q.serialize.get(name) {
                    let function = match kind {
                        NativeType::Json if self.config.server_version < Version::V19c => {
                            return Err(Error::Unsupported(
                                "JSON_SERIALIZE requires Oracle 19c or newer.",
                            ));
                        }
                        NativeType::Vector if self.config.server_version < Version::V23ai => {
                            return Err(Error::Unsupported(
                                "VECTOR_SERIALIZE requires Oracle 23ai or newer.",
                            ));
                        }
                        NativeType::Json => "json_serialize",
                        NativeType::Vector => "vector_serialize",
                    };
                    let label = alias.unwrap_or_else(|| name.rsplit('.').next().unwrap_or(name));
                    return Ok(format!(
                        "{function}({field} returning clob) as {}",
                        ident(label)
                    ));
                }
                if let Some(alias) = alias {
                    field.push_str(&format!(" as {}", ident(alias)));
                }
                Ok(field)
            })
            .collect::<Result<Vec<_>>>()?;
        for (column, vector, label) in &q.distances {
            let field = self.column(column)?;
            fields.push(format!(
                "{} as {}",
                self.vector_distance(&field, vector)?,
                ident(label)
            ));
        }
        Ok(fields.join(", "))
    }

    pub(super) fn select(&mut self, q: &Select) -> Result<String> {
        self.select_projected(q, None)
    }

    pub(super) fn select_projected(
        &mut self,
        q: &Select,
        override_columns: Option<&str>,
    ) -> Result<String> {
        let modern = self.config.server_version >= Version::V12c && q.lock.is_none();
        let mut sql = "select ".to_owned();
        if modern
            && q.unions.is_empty()
            && q.group_limit.is_none()
            && let Some(limit) = q.limit
        {
            sql.push_str(&format!("/*+ FIRST_ROWS({limit}) */ "));
        }
        if q.distinct {
            sql.push_str("distinct ");
        }
        let mut projection = match override_columns {
            Some(sql) => sql.to_owned(),
            None => self.projection(q)?,
        };
        if let Some((_, column)) = &q.group_limit {
            if !q.unions.is_empty() || q.lock.is_some() {
                return Err(Error::Invalid(
                    "group limits cannot be combined with unions or locks".into(),
                ));
            }
            if projection == "*" {
                let name = q.table.split_whitespace().next_back().unwrap_or_default();
                projection = self.column(&format!("{name}.*"))?;
            }
            let mut order = self.order(q)?;
            if order.is_empty() {
                order = " order by null".into();
            }
            projection.push_str(&format!(
                ", row_number() over (partition by {}{order}) as \"LARAVEL_ROW\"",
                self.column(column)?
            ));
        }
        sql.push_str(&format!("{projection} from {}", self.source(q)?));
        sql.push_str(&self.joins(q)?);
        sql.push_str(&self.conditions(&q.filters, "where")?);
        if !q.groups.is_empty() {
            let groups = q
                .groups
                .iter()
                .map(|name| self.column(name))
                .collect::<Result<Vec<_>>>()?;
            sql.push_str(&format!(" group by {}", groups.join(", ")));
        }
        sql.push_str(&self.conditions(&q.havings, "having")?);
        if !q.unions.is_empty() {
            sql = format!("({sql})");
            for (all, other) in &q.unions {
                let op = if *all { "union all" } else { "union" };
                sql.push_str(&format!(" {op} ({})", self.select(other)?));
            }
        }
        if q.group_limit.is_none() {
            sql.push_str(&self.order(q)?);
        }
        let offset = q.offset.unwrap_or_default();
        if let Some((limit, _)) = q.group_limit {
            let end = checked_end(offset, limit)?;
            sql = format!("select * from ({sql}) \"LARAVEL_TABLE\" where \"LARAVEL_ROW\" <= {end}");
            if offset > 0 {
                sql.push_str(&format!(" and \"LARAVEL_ROW\" > {offset}"));
            }
            sql.push_str(" order by \"LARAVEL_ROW\"");
        } else if q.limit.is_some() || q.offset.is_some() {
            if modern {
                sql.push_str(&format!(" offset {offset} rows"));
                if let Some(limit) = q.limit {
                    sql.push_str(&format!(" fetch next {limit} rows only"));
                }
            } else if q.limit == Some(1) && q.offset.is_none() {
                sql = format!("select * from ({sql}) where rownum = 1");
            } else {
                let start = checked_end(offset, 1)?;
                let constraint = match q.limit {
                    Some(n) => format!("between {start} and {}", checked_end(offset, n)?),
                    None => format!(">= {start}"),
                };
                sql = format!(
                    "select {} from ( select rownum AS \"rn\", t1.* from ({sql}) t1 ) t2 where t2.\"rn\" {constraint}",
                    legacy_columns(q)
                );
            }
        }
        if let Some(lock) = q.lock {
            sql.push_str(" for update");
            match lock {
                Lock::Update => (),
                Lock::NoWait => sql.push_str(" nowait"),
                Lock::SkipLocked => sql.push_str(" skip locked"),
                Lock::Wait(n) => sql.push_str(&format!(" wait {n}")),
            }
        }
        Ok(sql)
    }
}

fn checked_end(offset: u64, count: u64) -> Result<u64> {
    offset
        .checked_add(count)
        .ok_or_else(|| Error::Invalid("pagination overflow".into()))
}

fn legacy_columns(q: &Select) -> String {
    if q.columns.is_empty() && q.distances.is_empty() {
        return "t2.*".into();
    }
    let mut names = Vec::new();
    for column in &q.columns {
        let (name, alias) = alias(column);
        if name.contains('*') || (name.contains("->") && alias.is_none()) {
            return "t2.*".into();
        }
        let name = alias.unwrap_or_else(|| name.rsplit('.').next().unwrap_or(name));
        names.push(format!("t2.{}", ident(name)));
    }
    names.extend(
        q.distances
            .iter()
            .map(|(_, _, label)| format!("t2.{}", ident(label))),
    );
    names.join(", ")
}
