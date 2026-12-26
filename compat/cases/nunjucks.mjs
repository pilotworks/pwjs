import n from 'nunjucks/browser/nunjucks.js'; show(n.renderString('{% for i in [1,2,3] %}{{ loop.index }}-{{ i|float * 2 }}{% if not loop.last %},{% endif %}{% endfor %} {{ "a b"|title }}',{}));
